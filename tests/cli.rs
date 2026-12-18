use std::path::Path;
use std::process::Command;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use tempfile::TempDir;

mod common;
use common::jj_available;

fn jjpr() -> assert_cmd::Command {
    cargo_bin_cmd!("jjpr")
}

fn run_cmd(program: &str, args: &[&str], dir: &Path) {
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("failed to run {program}: {e}"));
    assert!(
        output.status.success(),
        "{} {} failed: {}",
        program,
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Create a jj repo with a self-hosted Forgejo remote and a repo-local config
/// that sets `forge = "forgejo"` with a custom token env var.
fn setup_forgejo_config_repo(forge_token_env: &str) -> (TempDir, TempDir) {
    let origin_dir = TempDir::new().expect("create temp dir");
    let repo_dir = TempDir::new().expect("create temp dir");

    run_cmd("git", &["init", "--bare"], origin_dir.path());
    run_cmd("jj", &["git", "init", "--colocate"], repo_dir.path());

    let repo = repo_dir.path();
    run_cmd(
        "jj",
        &["config", "set", "--repo", "user.name", "Test"],
        repo,
    );
    run_cmd(
        "jj",
        &["config", "set", "--repo", "user.email", "t@t.dev"],
        repo,
    );

    // Self-hosted Forgejo URL that won't be auto-detected
    run_cmd(
        "jj",
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://forgejo.mycompany.com/team/project.git",
        ],
        repo,
    );

    // Create a commit and bookmark so submit gets past bookmark inference
    run_cmd("jj", &["new", "-m", "test change"], repo);
    std::fs::write(repo.join("file.txt"), "test").expect("write file");
    run_cmd("jj", &["bookmark", "set", "test-branch"], repo);

    // Write repo-local config
    let config = format!("forge = \"forgejo\"\nforge_token_env = \"{forge_token_env}\"\n");
    std::fs::write(repo.join(".jj").join("jjpr.toml"), config).expect("write config");

    (origin_dir, repo_dir)
}

#[test]
fn test_help_shows_usage() {
    jjpr()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("Manage stacked pull requests"))
        .stdout(predicate::str::contains("Run with no arguments"))
        .stdout(predicate::str::contains("read-only"))
        .stdout(predicate::str::contains("submit"))
        .stdout(predicate::str::contains("auth"));
}

#[test]
fn test_status_alias_st_dispatches_to_status() {
    // `st` is a visible alias for `status`, matching jj's built-in. Checked via
    // --help so there's no repo dependency: an unknown subcommand would instead
    // exit non-zero with "unrecognized subcommand".
    jjpr()
        .args(["st", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("mergeability"))
        .stdout(predicate::str::contains("--all"));
}

#[test]
fn test_submit_help() {
    jjpr()
        .args(["submit", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Push bookmarks and create/update pull requests",
        ))
        .stdout(predicate::str::contains("--reviewer"))
        .stdout(predicate::str::contains("--remote"))
        .stdout(predicate::str::contains("--draft"))
        .stdout(predicate::str::contains("--ready"))
        .stdout(predicate::str::contains("--dry-run"));
}

#[test]
fn test_auth_help() {
    jjpr()
        .args(["auth", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Manage forge authentication"))
        .stdout(predicate::str::contains("test"))
        .stdout(predicate::str::contains("setup"));
}

#[test]
fn test_auth_test_help() {
    jjpr()
        .args(["auth", "test", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Test forge authentication"));
}

#[test]
fn test_auth_setup_help() {
    jjpr()
        .args(["auth", "setup", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Show authentication setup instructions",
        ));
}

#[test]
fn test_draft_and_ready_conflict() {
    jjpr()
        .args(["submit", "--draft", "--ready"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

#[test]
fn test_version() {
    jjpr()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("jjpr"));
}

#[test]
fn test_version_short() {
    jjpr()
        .arg("-v")
        .assert()
        .success()
        .stdout(predicate::str::contains("jjpr"));
}

#[test]
fn test_help_shows_no_fetch() {
    jjpr()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("--no-fetch"));
}

#[test]
fn test_submit_help_shows_no_fetch() {
    jjpr()
        .args(["submit", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--no-fetch"));
}

#[test]
fn test_merge_help() {
    jjpr()
        .args(["merge", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Merge a stack of PRs from the bottom up",
        ))
        .stdout(predicate::str::contains("--merge-method"))
        .stdout(predicate::str::contains("--required-approvals"))
        .stdout(predicate::str::contains("--no-ci-check"))
        .stdout(predicate::str::contains("--remote"))
        .stdout(predicate::str::contains("--dry-run"));
}

#[test]
fn test_config_init_help() {
    jjpr()
        .args(["config", "init", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Create a default config file"));
}

#[test]
fn test_help_shows_merge_command() {
    jjpr()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("merge"))
        .stdout(predicate::str::contains("config"));
}

#[test]
fn test_submit_base_flag_in_help() {
    jjpr()
        .args(["submit", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--base"));
}

#[test]
fn test_merge_base_flag_in_help() {
    jjpr()
        .args(["merge", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--base"));
}

/// Issue #2 regression: when config sets forge_token_env to a custom var,
/// the error message must mention that var name, not the default "FORGEJO_TOKEN".
#[test]
fn test_submit_forgejo_custom_token_env_in_error() {
    if !jj_available() {
        eprintln!("skipping: jj not available");
        return;
    }

    let custom_env = "MY_CUSTOM_FORGEJO_TOKEN";
    let (_origin, repo) = setup_forgejo_config_repo(custom_env);

    jjpr()
        .args(["submit", "--no-fetch"])
        .current_dir(repo.path())
        .env_remove(custom_env)
        .env_remove("FORGEJO_TOKEN") // clear default fallback too
        .assert()
        .failure()
        .stderr(predicate::str::contains(custom_env));
}

/// Issue #2 regression (default path): when forge_token_env is NOT set in config,
/// the error should mention the default "FORGEJO_TOKEN".
#[test]
fn test_submit_forgejo_default_token_env_in_error() {
    if !jj_available() {
        eprintln!("skipping: jj not available");
        return;
    }

    let (_origin, repo) = setup_forgejo_config_repo("FORGEJO_TOKEN");

    jjpr()
        .args(["submit", "--no-fetch"])
        .current_dir(repo.path())
        .env_remove("FORGEJO_TOKEN")
        .assert()
        .failure()
        .stderr(predicate::str::contains("FORGEJO_TOKEN"));
}

/// Issue #1 regression: `auth test` for config-set Forgejo should use the
/// configured token env var, not silently pass None.
/// We verify the error mentions the custom env var (not the default).
#[test]
fn test_auth_test_forgejo_uses_custom_token_env() {
    if !jj_available() {
        eprintln!("skipping: jj not available");
        return;
    }

    let custom_env = "MY_FORGEJO_AUTH_TOKEN";
    let (_origin, repo) = setup_forgejo_config_repo(custom_env);

    // With the token NOT set, auth test should error mentioning the custom var.
    // Before the fix, it would pass None and hit the generic "FORGEJO_TOKEN not set" error.
    jjpr()
        .args(["auth", "test"])
        .current_dir(repo.path())
        .env_remove(custom_env)
        .env_remove("FORGEJO_TOKEN") // clear default fallback too
        .assert()
        .failure()
        .stderr(predicate::str::contains(custom_env));
}

/// A repo with two forge remotes and nothing else configured.
fn setup_two_forge_remotes() -> TempDir {
    let repo_dir = TempDir::new().expect("create temp dir");
    let repo = repo_dir.path();

    run_cmd("jj", &["git", "init", "--colocate"], repo);
    run_cmd(
        "jj",
        &["config", "set", "--repo", "user.name", "Test"],
        repo,
    );
    run_cmd(
        "jj",
        &["config", "set", "--repo", "user.email", "t@t.dev"],
        repo,
    );
    run_cmd(
        "jj",
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repo",
        ],
        repo,
    );
    run_cmd(
        "jj",
        &[
            "git",
            "remote",
            "add",
            "mirror",
            "https://github.com/owner/mirror",
        ],
        repo,
    );

    repo_dir
}

/// `auth test` must report AMBIGUITY when there are two forge remotes, not
/// "could not detect forge".
///
/// It previously said the latter, because `detect_forge_for_cwd` discarded every
/// error with `.ok()?`. That reads as "you have no supported remote" when the
/// truth is "you have two", and the advice it offered could not help. It matters
/// more than a stray string: jjpr's other forge errors tell you to run
/// `jjpr auth test`, so this was the diagnostic of last resort.
#[test]
fn auth_test_reports_ambiguity_rather_than_claiming_no_forge() {
    if !jj_available() {
        eprintln!("skipping: jj not available");
        return;
    }

    let repo = setup_two_forge_remotes();

    jjpr()
        .args(["auth", "test", "--no-fetch"])
        .current_dir(repo.path())
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("multiple forge remotes")
                .and(predicate::str::contains("origin"))
                .and(predicate::str::contains("mirror"))
                .and(predicate::str::contains("could not detect forge").not()),
        );
}

/// The ambiguity error tells you to use `--remote`, so `auth test` has to have
/// one. Naming a remote that is not a forge remote proves the flag reaches
/// `resolve_remote` rather than being accepted and ignored — an ignored flag
/// would fall back to the ambiguity error instead.
#[test]
fn auth_test_honours_the_remote_flag_its_error_recommends() {
    if !jj_available() {
        eprintln!("skipping: jj not available");
        return;
    }

    let repo = setup_two_forge_remotes();

    jjpr()
        .args(["auth", "test", "--no-fetch", "--remote", "nosuchremote"])
        .current_dir(repo.path())
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("nosuchremote")
                .and(predicate::str::contains("multiple forge remotes").not()),
        );
}

/// A jj repository with no remote and no bookmarks: enough for the status overview to run its jj
/// calls and stop at "No stacks found", with nothing reaching the network.
fn empty_jj_repo() -> TempDir {
    let dir = TempDir::new().expect("create temp dir");
    run_cmd("jj", &["git", "init"], dir.path());
    dir
}

#[test]
fn test_verbose_prints_each_jj_call_with_its_time() {
    if !jj_available() {
        return;
    }
    let repo = empty_jj_repo();
    let out = jjpr()
        .args(["--verbose", "--no-fetch"])
        .current_dir(repo.path())
        .output()
        .expect("run jjpr");
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let timed = timed_lines(&stderr);
    assert!(
        timed
            .iter()
            .any(|l| l.ends_with("jj --ignore-working-copy git remote list")),
        "{stderr}"
    );
    assert!(
        timed
            .iter()
            .any(|l| l.contains(" bookmark list ") && l.ends_with("--template <template>")),
        "the template is elided, not printed: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("No stacks found"), "{stdout}");
    assert!(
        !stdout.contains("ms]"),
        "verbose goes to stderr only: {stdout}"
    );
}

#[test]
fn test_without_verbose_no_call_is_printed() {
    if !jj_available() {
        return;
    }
    let repo = empty_jj_repo();
    let out = jjpr()
        .arg("--no-fetch")
        .current_dir(repo.path())
        .output()
        .expect("run jjpr");
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(timed_lines(&stderr).is_empty(), "{stderr}");
}

/// The lines shaped like a timed call, `[    12ms] what`, with the bracket stripped.
fn timed_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter_map(|l| {
            let rest = l.strip_prefix('[')?;
            let (ms, what) = rest.split_once("ms] ")?;
            ms.trim().parse::<u64>().ok().map(|_| what)
        })
        .collect()
}

#[test]
fn undo_and_redo_help_end_with_examples() {
    jjpr()
        .args(["undo", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Examples:\n  jjpr undo --dry-run"))
        .stdout(predicate::str::contains("jjpr undo --force"));
    jjpr()
        .args(["redo", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Examples:\n  jjpr redo --dry-run"));
}

#[test]
fn an_unknown_command_lists_the_real_ones() {
    jjpr()
        .arg("list")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("unrecognized subcommand 'list'"))
        .stderr(predicate::str::contains("jjpr's commands:\n  submit"))
        .stderr(predicate::str::contains("  checkout "))
        .stderr(predicate::str::contains("  undo    "));
}

#[test]
fn test_help_shows_checkout_command() {
    jjpr()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("checkout"));
}

#[test]
fn test_checkout_help() {
    jjpr()
        .args(["checkout", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Check out a pull request"))
        .stdout(predicate::str::contains("refs/pull/<N>/head"))
        .stdout(predicate::str::contains("refs/merge-requests/<N>/head"))
        .stdout(predicate::str::contains("--bookmark"))
        .stdout(predicate::str::contains("--remote"))
        .stdout(predicate::str::contains("--dry-run"));
}

#[test]
fn test_checkout_rejects_no_fetch() {
    jjpr()
        .args(["checkout", "42", "--no-fetch"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--no-fetch"));
}

#[test]
fn test_checkout_rejects_invalid_pr_ref() {
    for bad in [
        "0",
        "not-a-pr",
        "https://github.com/owner/repo/issues/42",
        "https://user:pass@github.com/owner/repo/pull/42",
    ] {
        jjpr()
            .args(["checkout", bad])
            .assert()
            .failure()
            .stderr(predicate::str::contains("invalid PR reference"));
    }
}

#[test]
fn test_checkout_cli_run_rejects_mismatched_host_before_network() {
    if !jj_available() {
        return;
    }
    let repo_dir = TempDir::new().expect("create temp dir");
    run_cmd("jj", &["git", "init", "--colocate"], repo_dir.path());
    run_cmd(
        "jj",
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repo.git",
        ],
        repo_dir.path(),
    );

    jjpr()
        .current_dir(repo_dir.path())
        .env("GITHUB_TOKEN", "test-dummy-token")
        .args(["checkout", "https://ghe.example.com/owner/repo/pull/42"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "host 'ghe.example.com' does not match remote 'origin' host 'github.com'",
        ));
}

#[test]
fn test_auth_setup_detects_remote_and_prints_instructions() {
    if !jj_available() {
        return;
    }
    let repo_dir = TempDir::new().expect("create temp dir");
    run_cmd("jj", &["git", "init", "--colocate"], repo_dir.path());
    run_cmd(
        "jj",
        &[
            "git",
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repo.git",
        ],
        repo_dir.path(),
    );

    jjpr()
        .current_dir(repo_dir.path())
        .args(["auth", "setup"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Detected forge: GitHub (from remote 'origin')",
        ))
        .stdout(predicate::str::contains("GitHub authentication options"));
}

#[test]
fn test_config_init_repo_writes_repo_config() {
    if !jj_available() {
        return;
    }
    let repo_dir = TempDir::new().expect("create temp dir");
    run_cmd("jj", &["git", "init", "--colocate"], repo_dir.path());

    jjpr()
        .current_dir(repo_dir.path())
        .args(["config", "init", "--repo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Created repo config"));
    assert!(repo_dir.path().join(".jj").join("jjpr.toml").exists());
}

#[test]
fn test_merge_outside_repo_fails_rather_than_succeeding() {
    let dir = TempDir::new().expect("create temp dir");
    jjpr()
        .current_dir(dir.path())
        .args(["merge", "--no-fetch"])
        .assert()
        .failure();
}
