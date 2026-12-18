//! Multi-forge e2e harness smoke test.
//!
//! Proves each configured forge driver can do the full cycle a feature test
//! relies on: clone, push a prefixed branch, open a PR/MR, read its
//! state/base/head-sha, round-trip a scoped dismiss-stale protection,
//! admin-merge it, and clean up. Gated by `JJPR_E2E`; each forge is skipped if
//! its CLI/token is absent. Run serially (real-forge state races in parallel):
//!
//!   JJPR_E2E=1 cargo test --test forge_e2e -- --test-threads=1 --nocapture

mod forge_e2e_harness;

use jjpr::forge::ForgeKind;

use forge_e2e_harness::{
    ForgeE2eContext, ForgeTestDriver, MergeMethod, OWNER, REPO, configured_drivers,
};

/// Poll jjpr's detection until it reports `want` (forge config propagates
/// asynchronously), returning the last value seen.
fn detect(forge: &dyn jjpr::forge::Forge, branch: &str, want: Option<bool>) -> Option<bool> {
    let mut got = None;
    for _ in 0..6 {
        got = forge
            .base_dismisses_stale_approvals(OWNER, REPO, branch)
            .ok()
            .flatten();
        if got == want {
            return got;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    got
}

#[test]
fn forge_harness_smoke_all_forges() {
    let drivers = configured_drivers();
    if drivers.is_empty() {
        return; // JJPR_E2E unset, or no forge configured
    }
    if !forge_e2e_harness::tool_available("jj") {
        eprintln!("Skipping: jj not available");
        return;
    }

    for driver in drivers {
        let name = driver.name();
        eprintln!("=== forge harness smoke: {name} ===");

        let ctx = ForgeE2eContext::new(driver);
        ctx.commit_bookmark("smoke", "smoke.txt", "e2e harness smoke");
        ctx.push("smoke");
        let head = ctx.prefixed("smoke");

        let num = ctx.driver.open_request(&head, "main", "e2e harness smoke");
        assert_eq!(
            ctx.driver.request_state(num),
            "open",
            "{name}: PR should be open"
        );
        assert_eq!(
            ctx.driver.request_base(num),
            "main",
            "{name}: base should be main"
        );
        assert!(
            !ctx.driver.request_head_sha(num).is_empty(),
            "{name}: head sha present"
        );
        assert_eq!(
            ctx.driver.find_request_by_head(&head),
            Some(num),
            "{name}: find by head"
        );

        // Scoped dismiss-stale protection round-trip (never touches main).
        ctx.driver.set_dismiss_stale(&head);
        ctx.driver.remove_protection(&head);

        // Land it, then confirm it reads as merged.
        ctx.driver.admin_merge(num, MergeMethod::MergeCommit);
        assert_eq!(
            ctx.driver.request_state(num),
            "merged",
            "{name}: should be merged"
        );

        eprintln!("=== {name}: OK ===");
        // ForgeE2eContext::drop cleans up everything under this run's prefix.
    }
}

/// Feature 2 e2e: jjpr's `base_dismisses_stale_approvals` reads real per-forge
/// protection. Configure dismiss-stale on a prefixed branch, assert detection
/// sees it, remove it, assert detection sees it gone. No approval / second
/// account needed — this reads config only.
#[test]
fn feature2_dismiss_stale_detection_all_forges() {
    let drivers = configured_drivers();
    if drivers.is_empty() {
        return;
    }
    if !forge_e2e_harness::tool_available("jj") {
        return;
    }

    for driver in drivers {
        let name = driver.name();
        // Captured before the driver moves into the context.
        let toggleable = driver.dismiss_stale_toggle_supported();
        eprintln!("=== feature2 detection: {name} ===");

        let ctx = ForgeE2eContext::new(driver);
        // A real prefixed branch to protect (GitLab's setting is project-level,
        // so the branch is just a label there).
        ctx.commit_bookmark("dsbase", "ds.txt", "e2e dismiss-stale base");
        ctx.push("dsbase");
        let branch = ctx.prefixed("dsbase");
        let forge = ctx.driver.jjpr_forge();

        // Every forge: the real detection READ works against the live API and
        // reports "off" for an unprotected branch.
        assert_eq!(
            detect(&*forge, &branch, Some(false)),
            Some(false),
            "{name}: baseline off"
        );

        if !toggleable {
            // Paywalled precondition (e.g. GitLab reset-on-push is Premium):
            // the "on" state can't be created on this account. jjpr still
            // handles it — the on-parse is unit-tested — and the read path above
            // is exercised e2e here. See the forge-e2e-testing skill.
            eprintln!(
                "=== {name}: toggle unavailable (Premium); on-state unit-tested, read path e2e-verified ==="
            );
            continue;
        }

        ctx.driver.set_dismiss_stale(&branch);
        assert_eq!(
            detect(&*forge, &branch, Some(true)),
            Some(true),
            "{name}: detect ON"
        );
        ctx.driver.remove_protection(&branch);
        assert_eq!(
            detect(&*forge, &branch, Some(false)),
            Some(false),
            "{name}: detect OFF"
        );

        eprintln!("=== {name}: detection round-trip OK ===");
    }
}

/// Poll until a PR appears for `bookmark`'s prefixed head (forge indexing after
/// `jjpr submit` is asynchronous).
fn find_pr(ctx: &ForgeE2eContext, bookmark: &str) -> u64 {
    let head = ctx.prefixed(bookmark);
    for _ in 0..8 {
        if let Some(n) = ctx.driver.find_request_by_head(&head) {
            return n;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    panic!("no PR found for head '{head}'");
}

/// The unchanged case is stable immediately; the changed case needs the
/// force-push to propagate, so poll until it differs. Returns the last SHA seen
/// so a failed expectation still reports a concrete value.
fn poll_head_sha(ctx: &ForgeE2eContext, number: u64, before: &str, expect_changed: bool) -> String {
    let mut last = ctx.driver.request_head_sha(number);
    if !expect_changed {
        return last;
    }
    for _ in 0..8 {
        if last != before {
            return last;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
        last = ctx.driver.request_head_sha(number);
    }
    last
}

/// Feature 1 e2e: when jjpr merges the bottom PR of a two-stack, its post-merge
/// reconcile force-pushes the descendant only when it genuinely must.
///
/// - **Merge-commit** landing leaves the bottom's commit in trunk, so the
///   descendant already sits on trunk: jjpr skips the rebase and force-push, and
///   the descendant's remote head SHA is **unchanged** (approvals would survive
///   under dismiss-stale).
/// - **Squash** landing orphans the descendant's parent, so the rebase and
///   force-push are unavoidable: the head SHA **changes** (the control case).
///
/// Either way jjpr retargets the descendant's base to trunk. To let jjpr merge
/// the bottom itself (the real Feature 1 code path) while leaving the descendant
/// open for inspection, the descendant is marked draft after submit — so jjpr
/// merges the bottom, reconciles the still-draft top, then stops at it.
#[test]
fn feature1_skip_rebase_preserves_descendant_sha_all_forges() {
    let drivers = configured_drivers();
    if drivers.is_empty() {
        return;
    }
    if !forge_e2e_harness::tool_available("jj") {
        return;
    }

    for driver in drivers {
        let name = driver.name();
        let squash_rewrites = driver.squash_rewrites_history();
        eprintln!("=== feature1 skip-rebase: {name} ===");
        // The feature: a merge-commit landing keeps the descendant's SHA.
        feature1_scenario(driver.boxed(), MergeMethod::MergeCommit, false, name);
        // Control: a squash landing that rewrites history forces the rebase.
        if squash_rewrites {
            feature1_scenario(driver.boxed(), MergeMethod::Squash, true, name);
        } else {
            eprintln!(
                "=== {name}: squash control skipped (single-commit squash fast-forwards; \
                 rebase direction covered by GitHub e2e + unit tests) ==="
            );
        }
        eprintln!("=== {name}: feature1 OK ===");
    }
}

fn feature1_scenario(
    driver: Box<dyn ForgeTestDriver>,
    method: MergeMethod,
    expect_sha_changed: bool,
    name: &str,
) {
    let method_flag = match method {
        MergeMethod::MergeCommit => "merge",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
    };
    let ctx = ForgeE2eContext::new(driver);
    // A two-high stack rooted on trunk: bottom ← top. Titles are unique per run
    // and distinct from each other so Codeberg's "similarly named issues"
    // anti-spam throttle doesn't fire on the shared sandbox.
    ctx.commit_bookmark("f1bot", "f1bot.txt", &format!("f1 base {}", ctx.prefix));
    ctx.commit_bookmark("f1top", "f1top.txt", &format!("f1 leaf {}", ctx.prefix));

    let top_bookmark = ctx.prefixed("f1top");
    let out = ctx.run_jjpr(&["submit", &top_bookmark]);
    assert!(
        out.status.success(),
        "{name}: jjpr submit failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let bottom = find_pr(&ctx, "f1bot");
    let top = find_pr(&ctx, "f1top");
    let sha_before = ctx.driver.request_head_sha(top);
    assert!(
        !sha_before.is_empty(),
        "{name}: descendant head sha present before merge"
    );

    // Mark only the top draft (blocked) so jjpr merges the bottom and reconciles
    // the top without merging it.
    ctx.driver.make_draft(top);
    let out = ctx.run_jjpr(&[
        "merge",
        "--merge-method",
        method_flag,
        "--required-approvals",
        "0",
        "--no-ci-check",
        &top_bookmark,
    ]);
    assert!(
        out.status.success(),
        "{name}: jjpr merge failed ({method:?}): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        ctx.driver.request_state(bottom),
        "merged",
        "{name}: jjpr should have merged the bottom ({method:?})\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    // The draft top must survive for inspection; if a forge ignored the draft on
    // create, jjpr would have merged it too and this catches it clearly.
    assert_eq!(
        ctx.driver.request_state(top),
        "open",
        "{name}: draft descendant should stay open ({method:?})"
    );

    assert_eq!(
        ctx.driver.request_base(top),
        "main",
        "{name}: descendant base retargeted to trunk ({method:?})"
    );

    let sha_after = poll_head_sha(&ctx, top, &sha_before, expect_sha_changed);
    if expect_sha_changed {
        assert_ne!(
            sha_after, sha_before,
            "{name}: squash landing must rebase and force-push the descendant"
        );
    } else {
        assert_eq!(
            sha_after, sha_before,
            "{name}: merge-commit landing must skip the rebase and preserve the descendant SHA"
        );
    }
}

/// A divergent change in the stack must stop the REAL binary before it pushes.
///
/// Everything else covering this is stubbed or library-level, and the skill's
/// warning applies exactly here: a green library suite does not prove the binary
/// works, because the binary re-derives forge detection, token resolution and
/// the API base from the clone. This drives `jjpr submit` for real and asserts
/// the safety property directly — no branch reached the forge and no PR was
/// opened.
///
/// Safe to run against the shared sandbox: everything is prefixed, and if the
/// refusal ever regresses the pushed refs are exactly what `Drop` cleans up.
#[test]
#[allow(clippy::too_many_lines)]
fn divergent_change_refuses_before_pushing_all_forges() {
    let drivers = configured_drivers();
    if drivers.is_empty() {
        return;
    }
    if !forge_e2e_harness::tool_available("jj") {
        return;
    }

    for driver in drivers {
        let name = driver.name();
        eprintln!("=== divergence refusal: {name} ===");
        let ctx = ForgeE2eContext::new(driver);

        // A normal bottom segment, then a change we deliberately diverge.
        ctx.commit_bookmark("dvbot", "dvbot.txt", &format!("dv base {}", ctx.prefix));

        // Concurrent rewrites of one change reconcile to a divergent change.
        //
        // The two copies must differ, but in DIFFERENT FILES. Identical diffs make
        // the rebase below produce an empty commit that jj drops; the same file
        // with different content makes it CONFLICT, and jjpr's conflict check runs
        // before the divergence check, so the test would assert the wrong refusal.
        // Adding a file on one side only gives a clean, non-empty rebase.
        let top_file = ctx.prefixed("dvtop.txt");
        let extra_file = ctx.prefixed("dvextra.txt");
        std::fs::write(ctx.repo_path.join(&top_file), "one\n").expect("write");
        ctx.run_jj(&["describe", "-m", &format!("dv leaf {}", ctx.prefix)]);
        let good_op = ctx
            .run_jj(&["op", "log", "--no-graph", "-T", "id.short() ++ \"\\n\""])
            .lines()
            .next()
            .expect("an operation")
            .trim()
            .to_string();
        // "ours" gains an extra file; "theirs" (at the older operation) only gains
        // a new description, so its diff is a strict subset of ours.
        std::fs::write(ctx.repo_path.join(&extra_file), "extra\n").expect("write");
        ctx.run_jj(&["status"]);
        ctx.run_jj(&[
            "--at-operation",
            &good_op,
            "describe",
            "-m",
            &format!("dv leaf alt {}", ctx.prefix),
        ]);
        ctx.run_jj(&["status"]);

        // Identify the copies by description: "ours" kept the original message and
        // carries the extra file; "theirs" was re-described at the older operation.
        let listing = ctx.run_jj(&[
            "--ignore-working-copy",
            "log",
            "-r",
            "divergent()",
            "--no-graph",
            "-T",
            "commit_id.short() ++ \" \" ++ description.first_line() ++ \"\\n\"",
        ]);
        let pick = |marker: &str| -> String {
            listing
                .lines()
                .find(|l| l.contains(marker))
                .unwrap_or_else(|| {
                    panic!("{name}: no divergent copy matching {marker:?}:\n{listing}")
                })
                .split_whitespace()
                .next()
                .expect("a commit id")
                .to_string()
        };
        let theirs = pick("dv leaf alt");
        let ours = listing
            .lines()
            .filter(|l| !l.contains("dv leaf alt"))
            .find(|l| l.contains("dv leaf"))
            .map(|l| {
                l.split_whitespace()
                    .next()
                    .expect("a commit id")
                    .to_string()
            })
            .unwrap_or_else(|| panic!("{name}: no 'ours' copy:\n{listing}"));
        assert_ne!(
            ours, theirs,
            "{name}: two distinct copies expected:\n{listing}"
        );

        // Stack OURS on THEIRS: ours' diff is a superset, so this is clean and
        // non-empty, leaving both copies in the range submit would push.
        ctx.run_jj(&["rebase", "-r", &ours, "-d", &theirs]);
        // The rebase gave "ours" a new commit id, so find it as the divergent
        // descendant of "theirs" — which did not move.
        let upper = ctx
            .run_jj(&[
                "--ignore-working-copy",
                "log",
                "-r",
                &format!("divergent() & (descendants({t}) ~ {t})", t = theirs),
                "--no-graph",
                "-T",
                "commit_id.short() ++ \"\\n\"",
            ])
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .expect("the rebased copy")
            .to_string();

        let lower_bm = ctx.prefixed("dvlow");
        let upper_bm = ctx.prefixed("dvup");
        ctx.run_jj(&["bookmark", "create", &lower_bm, "-r", &theirs]);
        ctx.run_jj(&["bookmark", "create", &upper_bm, "-r", &upper]);
        ctx.run_jj(&["new", &upper_bm]);

        // The real binary, no dry-run: refusing is the behaviour under test.
        let out = ctx.run_jjpr(&["submit", &upper_bm]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);

        assert!(
            !out.status.success(),
            "{name}: submit must fail\nstdout:{stdout}\nstderr:{stderr}"
        );
        assert!(
            stderr.contains("divergent"),
            "{name}: must say why: {stderr}"
        );
        assert!(
            stderr.contains("jj abandon"),
            "{name}: must give the remedy: {stderr}"
        );
        assert!(
            stderr.contains(&theirs) && stderr.contains(&upper),
            "{name}: must name BOTH commits ({theirs}, {upper}): {stderr}"
        );

        // The safety property: nothing reached the forge.
        for bm in [&lower_bm, &upper_bm] {
            assert!(
                ctx.driver.find_request_by_head(bm).is_none(),
                "{name}: no pull request may exist for {bm}"
            );
        }
        let remotes = ctx.run_jj(&[
            "bookmark",
            "list",
            "--all-remotes",
            "-T",
            "name ++ \"@\" ++ remote ++ \"\\n\"",
        ]);
        for bm in [&lower_bm, &upper_bm] {
            assert!(
                !remotes.contains(&format!("{bm}@origin")),
                "{name}: {bm} must not have been pushed:\n{remotes}"
            );
        }
        eprintln!("=== {name}: divergence refusal OK ===");
    }
}

/// Issue #10 against each real forge: the bottom PR of a stack is squash-merged
/// on the forge and its branch deleted, then a plain `jj git fetch` (not
/// jjpr's) deletes the bookmark, leaving nothing local to say those commits
/// merged. `jjpr submit` must still find the merged PR by its head commit,
/// rebase the survivor onto trunk, and push it without the merged commits.
#[test]
fn out_of_band_squash_merge_restacks_after_a_plain_fetch_all_forges() {
    let drivers = configured_drivers();
    if drivers.is_empty() {
        return;
    }
    if !forge_e2e_harness::tool_available("jj") {
        return;
    }

    for driver in drivers {
        let name = driver.name();
        eprintln!("=== out-of-band squash: {name} ===");
        let ctx = ForgeE2eContext::new(driver);
        // Two commits in the bottom, so the squash rewrites history on every
        // forge (a single-commit squash can fast-forward on GitLab and Forgejo).
        let p = ctx.prefix.clone();
        ctx.commit_bookmark("obbot", "ob1.txt", &format!("ob base one {p}"));
        ctx.commit_bookmark("obbot", "ob2.txt", &format!("ob base two {p}"));
        ctx.commit_bookmark("obtop", "obtop.txt", &format!("ob leaf {p}"));
        let top = ctx.prefixed("obtop");
        let out = ctx.run_jjpr(&["submit", &top]);
        assert!(
            out.status.success(),
            "{name}: first submit: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let bottom_pr = find_pr(&ctx, "obbot");
        let top_pr = find_pr(&ctx, "obtop");
        let pushed_top = ctx.driver.request_head_sha(top_pr);

        ctx.driver.admin_squash_deleting_branch(bottom_pr);
        assert_eq!(ctx.driver.request_state(bottom_pr), "merged", "{name}");
        ctx.run_jj(&["git", "fetch"]);
        let bottom = ctx.prefixed("obbot");
        let left = ctx.run_jj(&["bookmark", "list", &bottom]);
        assert!(
            left.trim().is_empty(),
            "{name}: the plain fetch deleted it: {left}"
        );

        let out = ctx.run_jjpr(&["submit", &top]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{name}: second submit: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            stdout.contains(&format!("Rebasing '{top}' onto main")),
            "{name}: {stdout}"
        );
        let carried = ctx.run_jj(&[
            "log",
            "--no-graph",
            "-r",
            &format!("trunk()..{top}"),
            "-T",
            "description.first_line() ++ \"\\n\"",
        ]);
        assert_eq!(carried.trim(), format!("ob leaf {p}"), "{name}");
        let local = ctx.run_jj(&["log", "--no-graph", "-r", &top, "-T", "commit_id"]);
        let open_top = find_pr(&ctx, "obtop");
        let remote = poll_head_sha(&ctx, open_top, &pushed_top, true);
        assert_eq!(
            remote,
            local.trim(),
            "{name}: the survivor's PR got the rebase"
        );
        eprintln!("=== {name}: out-of-band squash OK ===");
    }
}

/// Backoff reads each forge's own rate-limit headers. This asks each real
/// forge for the sandbox repository and checks what it sends: GitHub and
/// GitLab say when the quota refills, which jjpr would wait for after a 429.
/// Forgejo sends none unless an instance configures limits, so jjpr waits a
/// minute there; that is reported, not asserted.
#[test]
fn rate_limit_headers_are_read_from_each_real_forge() {
    let drivers = configured_drivers();
    for driver in drivers {
        let name = driver.name();
        let (url, header, value) = match name {
            "github" => {
                let token = jjpr::forge::token::resolve_token(ForgeKind::GitHub, None, None)
                    .expect("github token");
                let url = format!("https://api.github.com/repos/{OWNER}/{REPO}");
                (url, "Authorization", format!("Bearer {token}"))
            }
            "gitlab" => {
                let token =
                    jjpr::forge::token::resolve_token(ForgeKind::GitLab, Some("gitlab.com"), None)
                        .expect("gitlab token");
                let url = format!("https://gitlab.com/api/v4/projects/{OWNER}%2F{REPO}");
                (url, "Authorization", format!("Bearer {token}"))
            }
            _ => {
                let token = std::env::var("FORGEJO_TOKEN").expect("FORGEJO_TOKEN");
                let url = format!("https://codeberg.org/api/v1/repos/{OWNER}/{REPO}");
                (url, "Authorization", format!("token {token}"))
            }
        };
        let resp = ureq::get(&url)
            .header(header, &value)
            .call()
            .expect("request");
        assert_eq!(resp.status().as_u16(), 200, "{name}");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let reset = jjpr::forge::backoff::reset_at(resp.headers());
        let wait = jjpr::forge::backoff::wait(429, resp.headers(), now);
        eprintln!("=== {name}: reset {reset:?}, a 429 now would wait {wait:?} ===");
        assert!(wait.is_some(), "{name}: a 429 always gets a wait");
        if name != "forgejo" {
            let at = reset.unwrap_or_else(|| panic!("{name} sends its quota reset time"));
            assert!(
                at + 5 >= now && at <= now + 3 * 3600,
                "{name}: reset {at}, now {now}"
            );
        }
    }
}

fn verify_checked_out(
    ctx: &ForgeE2eContext,
    bookmark: &str,
    expected_sha: &str,
    expected_file: &str,
    name: &str,
) {
    let target = ctx
        .run_jj(&[
            "log",
            "--no-graph",
            "-r",
            &format!("bookmarks(exact:{bookmark:?})"),
            "-T",
            "commit_id",
        ])
        .trim()
        .to_string();
    assert_eq!(
        target, expected_sha,
        "{name}: bookmark '{bookmark}' must point to PR head"
    );
    let parent_bm = ctx
        .run_jj(&[
            "log",
            "--no-graph",
            "-r",
            "@-",
            "-T",
            "local_bookmarks.map(|b| b.name()).join(\",\")",
        ])
        .trim()
        .to_string();
    assert!(
        parent_bm.split(',').any(|b| b == bookmark),
        "{name}: working copy @ should sit on '{bookmark}', got @- bookmarks '{parent_bm}'"
    );
    assert!(
        ctx.repo_path.join(expected_file).exists(),
        "{name}: expected file '{expected_file}' in working copy after checkout"
    );
}

#[test]
fn checkout_pr_by_number_and_url_all_forges() {
    let drivers = configured_drivers();
    if drivers.is_empty() {
        return;
    }
    if !forge_e2e_harness::tool_available("jj") || !forge_e2e_harness::tool_available("git") {
        return;
    }

    for driver in drivers {
        let name = driver.name();
        eprintln!("=== checkout e2e: {name} ===");

        // Clone the local checkout BEFORE the author pushes the PR branches so
        // it does not already have them in refs/remotes/origin/*.
        let ctx_local = ForgeE2eContext::new(driver.boxed());
        let ctx_author = ForgeE2eContext::new(driver);

        ctx_author.commit_bookmark(
            "co1",
            "co1.txt",
            &format!("checkout one {}", ctx_author.prefix),
        );
        ctx_author.push("co1");
        let head1 = ctx_author.prefixed("co1");
        let pr1 = ctx_author.driver.open_request(
            &head1,
            "main",
            &format!("co one {}", ctx_author.prefix),
        );
        let sha1 = ctx_author.driver.request_head_sha(pr1);

        ctx_author.run_jj(&["new", "main"]);
        ctx_author.commit_bookmark(
            "co2",
            "co2.txt",
            &format!("checkout two {}", ctx_author.prefix),
        );
        ctx_author.push("co2");
        let head2 = ctx_author.prefixed("co2");
        let pr2 = ctx_author.driver.open_request(
            &head2,
            "main",
            &format!("co two {}", ctx_author.prefix),
        );
        let sha2 = ctx_author.driver.request_head_sha(pr2);
        let url2 = ctx_author.driver.request_url(pr2);

        let out = ctx_local.run_jjpr(&["checkout", &pr1.to_string()]);
        assert!(
            out.status.success(),
            "{name}: checkout by number failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        verify_checked_out(
            &ctx_local,
            &head1,
            &sha1,
            &ctx_author.prefixed("co1.txt"),
            name,
        );

        let out = ctx_local.run_jjpr(&["checkout", &url2]);
        assert!(
            out.status.success(),
            "{name}: checkout by URL failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        verify_checked_out(
            &ctx_local,
            &head2,
            &sha2,
            &ctx_author.prefixed("co2.txt"),
            name,
        );

        // Merge PR1 and delete its remote branch, then check it out via
        // refs/pull/N/head (or merge-requests/N/head) and verify `jj git fetch`
        // preserves the local bookmark.
        ctx_author.driver.admin_squash_deleting_branch(pr1);
        ctx_local.run_jj(&["bookmark", "forget", &head1]);
        ctx_local.run_jj(&["git", "fetch"]);
        let merged_bm = ctx_local.prefixed("merged-co1");
        let out = ctx_local.run_jjpr(&["checkout", &pr1.to_string(), "--bookmark", &merged_bm]);
        assert!(
            out.status.success(),
            "{name}: checkout merged/deleted-branch PR failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        verify_checked_out(
            &ctx_local,
            &merged_bm,
            &sha1,
            &ctx_author.prefixed("co1.txt"),
            name,
        );
        ctx_local.run_jj(&["git", "fetch"]);
        let still_there = ctx_local.run_jj(&["bookmark", "list", &merged_bm]);
        assert!(
            still_there.contains(&merged_bm),
            "{name}: bookmark '{merged_bm}' should survive subsequent jj git fetch: {still_there}"
        );

        eprintln!("=== {name}: checkout OK ===");
    }
}

/// Optional fork-PR e2e test: requires account B's token in
/// `JJPR_E2E_GITHUB_TOKEN_B` / `JJPR_E2E_GITLAB_TOKEN_B` /
/// `JJPR_E2E_FORGEJO_TOKEN_B` (per `forge-e2e-testing`). Skips with a printed
/// notice when B's token is not configured.
#[test]
fn checkout_fork_pr_when_second_account_configured() {
    let drivers = configured_drivers();
    if drivers.is_empty() {
        return;
    }
    if !forge_e2e_harness::tool_available("jj") || !forge_e2e_harness::tool_available("git") {
        return;
    }

    for driver in drivers {
        let name = driver.name();
        let (env_var, default_owner) = match name {
            "github" => ("JJPR_E2E_GITHUB_TOKEN_B", "michaeldhopkins2"),
            "gitlab" => ("JJPR_E2E_GITLAB_TOKEN_B", "michaeldhopkinsseconduser"),
            _ => ("JJPR_E2E_FORGEJO_TOKEN_B", "michaeldhopkinsotheruser"),
        };
        let Ok(token_b) = std::env::var(env_var).map(|v| v.trim().to_string()) else {
            eprintln!("Skipping {name} fork e2e ({env_var} unset)");
            continue;
        };
        if token_b.is_empty() {
            eprintln!("Skipping {name} fork e2e ({env_var} empty)");
            continue;
        }
        let fork_owner =
            std::env::var(format!("JJPR_E2E_{}_FORK_OWNER", name.to_ascii_uppercase()))
                .unwrap_or_else(|_| default_owner.to_string());

        eprintln!("=== checkout fork e2e: {name} ({fork_owner}) ===");
        let ctx_local = ForgeE2eContext::new(driver);
        let branch = ctx_local.prefixed("forkco");
        let file = ctx_local.prefixed("fork.txt");
        let pr_num = open_fork_pr_for_test(
            name,
            &*ctx_local.driver,
            &fork_owner,
            &token_b,
            &branch,
            &file,
            &format!("fork checkout {}", ctx_local.prefix),
        );
        let sha = ctx_local.driver.request_head_sha(pr_num);
        let expected_bm = format!("pr-{pr_num}");

        let out = ctx_local.run_jjpr(&["checkout", &pr_num.to_string()]);
        assert!(
            out.status.success(),
            "{name}: checkout fork PR failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        verify_checked_out(&ctx_local, &expected_bm, &sha, &file, name);
        let branch_bm = ctx_local.run_jj(&["bookmark", "list", &branch]);
        assert!(
            branch_bm.trim().is_empty(),
            "{name}: fork branch name '{branch}' must not be created: {branch_bm}"
        );
        ctx_local.run_jj(&["git", "fetch"]);
        let still_there = ctx_local.run_jj(&["bookmark", "list", &expected_bm]);
        assert!(
            still_there.contains(&expected_bm),
            "{name}: fork bookmark '{expected_bm}' should survive jj git fetch: {still_there}"
        );

        cleanup_fork_branch(name, &fork_owner, &token_b, &branch);
        eprintln!("=== {name}: fork checkout OK ===");
    }
}

fn push_fork_branch(
    forge_name: &str,
    upstream_url: &str,
    fork_owner: &str,
    token_b: &str,
    branch: &str,
    file: &str,
    title: &str,
) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let fork_url = match forge_name {
        "github" => format!("https://github.com/{fork_owner}/{REPO}.git"),
        "gitlab" => format!("https://gitlab.com/{fork_owner}/{REPO}.git"),
        _ => format!("https://codeberg.org/{fork_owner}/{REPO}.git"),
    };
    let git_user = match forge_name {
        "github" => "x-access-token",
        "gitlab" => "oauth2",
        _ => fork_owner,
    };
    let git = |dir: &std::path::Path, args: &[&str], pass_env: Option<&str>| {
        let mut cmd = std::process::Command::new("git");
        cmd.args([
            "-c",
            "user.name=Fork Tester",
            "-c",
            "user.email=fork@example.com",
        ]);
        if let Some(tok) = pass_env {
            cmd.args([
                "-c",
                "credential.helper=",
                "-c",
                "credential.helper=!f() { echo username=\"$JJPR_E2E_GIT_USER\"; echo password=\"$JJPR_E2E_GIT_PASS\"; }; f",
            ])
            .env("JJPR_E2E_GIT_USER", git_user)
            .env("JJPR_E2E_GIT_PASS", tok);
        }
        let out = cmd.args(args).current_dir(dir).output().expect("run git");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    git(tmp.path(), &["clone", "-q", upstream_url, "work"], None);
    let work = tmp.path().join("work");
    git(&work, &["checkout", "-q", "-b", branch], None);
    std::fs::write(work.join(file), format!("{file}\n")).expect("write");
    git(&work, &["add", file], None);
    git(&work, &["commit", "-q", "-m", title], None);
    git(
        &work,
        &[
            "push",
            "-q",
            &fork_url,
            &format!("HEAD:refs/heads/{branch}"),
        ],
        Some(token_b),
    );
}

fn open_fork_pr_for_test(
    forge_name: &str,
    driver: &dyn ForgeTestDriver,
    fork_owner: &str,
    token_b: &str,
    branch: &str,
    file: &str,
    title: &str,
) -> u64 {
    push_fork_branch(
        forge_name,
        &driver.clone_url(),
        fork_owner,
        token_b,
        branch,
        file,
        title,
    );

    let (api_url, auth_header, body) = match forge_name {
        "github" => (
            format!("https://api.github.com/repos/{OWNER}/{REPO}/pulls"),
            format!("Bearer {token_b}"),
            serde_json::json!({
                "title": title,
                "head": format!("{fork_owner}:{branch}"),
                "base": "main",
                "body": "e2e fork fixture",
            }),
        ),
        "gitlab" => {
            let enc_fork = format!("{fork_owner}%2F{REPO}");
            let enc_up = format!("{OWNER}%2F{REPO}");
            let up: serde_json::Value =
                ureq::get(&format!("https://gitlab.com/api/v4/projects/{enc_up}"))
                    .header("Authorization", &format!("Bearer {token_b}"))
                    .call()
                    .expect("upstream project")
                    .into_body()
                    .read_json()
                    .expect("json");
            let target_id = up["id"].as_u64().expect("target project id");
            (
                format!("https://gitlab.com/api/v4/projects/{enc_fork}/merge_requests"),
                format!("Bearer {token_b}"),
                serde_json::json!({
                    "title": title,
                    "source_branch": branch,
                    "target_branch": "main",
                    "target_project_id": target_id,
                    "description": "e2e fork fixture",
                }),
            )
        }
        _ => (
            format!("https://codeberg.org/api/v1/repos/{OWNER}/{REPO}/pulls"),
            format!("token {token_b}"),
            serde_json::json!({
                "title": title,
                "head": format!("{fork_owner}:{branch}"),
                "base": "main",
                "body": "e2e fork fixture",
            }),
        ),
    };

    let created: serde_json::Value = ureq::post(&api_url)
        .header("Authorization", &auth_header)
        .header("User-Agent", "jjpr-e2e")
        .send_json(&body)
        .expect("create fork PR")
        .into_body()
        .read_json()
        .expect("json");
    let num_key = if forge_name == "gitlab" {
        "iid"
    } else {
        "number"
    };
    created[num_key].as_u64().expect("fork PR number")
}

fn cleanup_fork_branch(forge_name: &str, fork_owner: &str, token_b: &str, branch: &str) {
    match forge_name {
        "github" => {
            let _ = ureq::delete(&format!(
                "https://api.github.com/repos/{fork_owner}/{REPO}/git/refs/heads/{branch}"
            ))
            .header("Authorization", &format!("Bearer {token_b}"))
            .header("User-Agent", "jjpr-e2e")
            .call();
        }
        "gitlab" => {
            let enc_fork = format!("{fork_owner}%2F{REPO}");
            let _ = ureq::delete(&format!(
                "https://gitlab.com/api/v4/projects/{enc_fork}/repository/branches/{branch}"
            ))
            .header("Authorization", &format!("Bearer {token_b}"))
            .call();
        }
        _ => {
            let _ = ureq::delete(&format!(
                "https://codeberg.org/api/v1/repos/{fork_owner}/{REPO}/branches/{branch}"
            ))
            .header("Authorization", &format!("token {token_b}"))
            .call();
        }
    }
}
