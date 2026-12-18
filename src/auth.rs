use anyhow::Result;

use crate::config;
use crate::connect::{build_forge, find_remote_host, find_repo_root};
use crate::forge::remote;
use crate::forge::{Forge, ForgeKind};
use crate::jj::{Jj, JjRunner};

struct DetectedForge {
    kind: ForgeKind,
    host: Option<String>,
    token: Option<String>,
    token_env_var: Option<String>,
    source: ForgeSource,
}

enum ForgeSource {
    Config,
    Remote(String),
}

fn print_forge_detection(detected: &DetectedForge) {
    let source = match &detected.source {
        ForgeSource::Config => "from config".to_string(),
        ForgeSource::Remote(name) => format!("from remote '{name}'"),
    };
    println!("Detected forge: {} ({source})", detected.kind);
}

/// Resolve which forge the current directory talks to.
fn detect_forge_for_cwd(preferred_remote: Option<&str>) -> Result<DetectedForge> {
    let repo_path = find_repo_root()?;
    let cfg = config::load_config_with_repo(Some(&repo_path))?;
    let jj = JjRunner::new(repo_path)?;
    let remotes = jj.get_git_remotes()?;

    if let Some(kind) = cfg.forge {
        let host = remote::pick_remote(&remotes, preferred_remote)
            .ok()
            .and_then(|r| remote::extract_host(&r.url).map(|s| s.to_string()));
        let env_var = cfg
            .forge_token_env
            .as_deref()
            .unwrap_or(kind.token_env_var());
        let token = std::env::var(env_var).ok();
        return Ok(DetectedForge {
            kind,
            host,
            token,
            token_env_var: Some(env_var.to_string()),
            source: ForgeSource::Config,
        });
    }

    let (remote_name, kind, _) = remote::resolve_remote(&remotes, preferred_remote)?;
    let host = find_remote_host(&remotes, &remote_name).map(|s| s.to_string());
    Ok(DetectedForge {
        kind,
        host,
        token: None,
        token_env_var: None,
        source: ForgeSource::Remote(remote_name),
    })
}

/// Run `jjpr auth test` for the detected forge.
pub fn run_test(preferred_remote: Option<&str>) -> Result<()> {
    let detected = detect_forge_for_cwd(preferred_remote)?;
    print_forge_detection(&detected);
    let forge = build_forge(
        detected.kind,
        detected.host.as_deref(),
        detected.token,
        detected.token_env_var.as_deref(),
    )?;
    test_auth(forge.as_ref())
}

/// Run `jjpr auth setup` for the detected forge, or print instructions for all forges.
pub fn run_setup(preferred_remote: Option<&str>) {
    match detect_forge_for_cwd(preferred_remote) {
        Ok(detected) => {
            print_forge_detection(&detected);
            print_auth_help(detected.kind);
        }
        Err(_) => print_auth_help_all(),
    }
}

/// Test forge authentication and display user info.
pub fn test_auth(forge: &dyn Forge) -> Result<()> {
    let login = forge.get_authenticated_user()?;
    println!("Authenticated as: {login}");
    Ok(())
}

/// Print authentication setup help for the given forge.
pub fn print_auth_help(kind: ForgeKind) {
    match kind {
        ForgeKind::GitHub => {
            println!("GitHub authentication options (in order of priority):\n");
            println!("  1. Set GITHUB_TOKEN (or GH_TOKEN) environment variable");
            println!("  2. Run `gh auth login` (jjpr reads gh's stored credentials)\n");
            println!("Verify: jjpr auth test");
        }
        ForgeKind::GitLab => {
            println!("GitLab authentication options (in order of priority):\n");
            println!("  1. Set GITLAB_TOKEN environment variable");
            println!("  2. Run `glab auth login` (jjpr reads glab's stored credentials)\n");
            println!("Verify: jjpr auth test");
        }
        ForgeKind::Forgejo => {
            println!("Forgejo/Codeberg authentication:\n");
            println!("  1. Generate a token in your Forgejo/Codeberg account settings");
            println!("  2. Set FORGEJO_TOKEN environment variable\n");
            println!("Verify: jjpr auth test");
        }
    }
}

/// Run `jjpr auth <subcommand>`.
pub fn run(command: crate::cli::AuthCommands) -> Result<()> {
    match command {
        crate::cli::AuthCommands::Test { remote } => run_test(remote.as_deref()),
        crate::cli::AuthCommands::Setup { remote } => {
            run_setup(remote.as_deref());
            Ok(())
        }
    }
}

/// Print authentication setup help for all supported forges.
pub fn print_auth_help_all() {
    println!("Could not detect forge from the current directory.\n");
    println!("Supported forges:\n");

    println!("--- GitHub ---");
    print_auth_help(ForgeKind::GitHub);
    println!();

    println!("--- GitLab ---");
    print_auth_help(ForgeKind::GitLab);
    println!();

    println!("--- Forgejo/Codeberg ---");
    print_auth_help(ForgeKind::Forgejo);
}
