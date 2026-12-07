#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Mutex;

use jjpr::forge::ForgeKind;
use jjpr::forge::token::resolve_token;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn write_executable(dir: &Path, name: &str, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write stub script");
    let mut perms = std::fs::metadata(&path).expect("stat script").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod +x");
}

fn with_stub_path<T>(stub_dir: &Path, f: impl FnOnce() -> T) -> T {
    let _guard = ENV_LOCK.lock().expect("env lock");
    let vars = ["PATH", "GITHUB_TOKEN", "GH_TOKEN", "GITLAB_TOKEN"];
    let saved: Vec<(&str, Option<String>)> =
        vars.iter().map(|&k| (k, std::env::var(k).ok())).collect();

    let new_path = match &saved[0].1 {
        Some(old) if !old.is_empty() => format!("{}:{old}", stub_dir.display()),
        _ => stub_dir.display().to_string(),
    };
    // SAFETY: this dedicated integration test binary only runs token fallback
    // tests and serializes every env mutation under `ENV_LOCK`.
    unsafe {
        std::env::set_var("PATH", new_path);
        std::env::remove_var("GITHUB_TOKEN");
        std::env::remove_var("GH_TOKEN");
        std::env::remove_var("GITLAB_TOKEN");
    }

    let out = f();

    // SAFETY: serialized by `ENV_LOCK`; restores original process environment.
    unsafe {
        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }
    out
}

#[test]
fn resolve_token_uses_gh_and_glab_cli_fallbacks() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. `gh auth token` succeeds -> returns trimmed token.
    write_executable(
        dir.path(),
        "gh",
        "#!/bin/sh\nif [ \"$1\" = \"auth\" ] && [ \"$2\" = \"token\" ]; then\n  echo \"  ghp_from_cli  \"\n  exit 0\nfi\nexit 1\n",
    );
    write_executable(
        dir.path(),
        "glab",
        "#!/bin/sh\ncase \"$*\" in\n  *--show-token*) echo \"  Token found in keyring: glpat_from_cli\" >&2 ;;\n  *) echo \"  Logged in\" >&2 ;;\nesac\n",
    );

    with_stub_path(dir.path(), || {
        let gh = resolve_token(ForgeKind::GitHub, None, None).expect("gh fallback");
        assert_eq!(gh, "ghp_from_cli");

        let glab = resolve_token(ForgeKind::GitLab, Some("gitlab.example.com"), None)
            .expect("glab fallback");
        assert_eq!(glab, "glpat_from_cli");
    });

    // 2. `gh` exits non-zero -> error (must not read stderr/stdout as token).
    write_executable(
        dir.path(),
        "gh",
        "#!/bin/sh\necho \"ghp_should_ignore\"\nexit 1\n",
    );
    with_stub_path(dir.path(), || {
        assert!(resolve_token(ForgeKind::GitHub, None, None).is_err());
    });

    // 3. `gh` exits 0 with blank output -> error.
    write_executable(dir.path(), "gh", "#!/bin/sh\necho \"   \"\nexit 0\n");
    with_stub_path(dir.path(), || {
        assert!(resolve_token(ForgeKind::GitHub, None, None).is_err());
    });
}
