# Fuzzing: CI, baseline and finds

Continues `docs/agents/fuzzing.md`.

**CI fuzzing is a replay gate plus a burst on main; the nightly was retired on 2026-09-26.** `fuzz-replay.yml` replays every target's cached corpus on each push and PR (gate). `fuzz.yml` runs on push to `main` and dispatch (`max_total_time` input for longer runs after parser changes): one job per target running `fuzz/burst.sh` (~180s single-process mutation, `-merge=1` into the restored corpus, saved under `fuzz-corpus-<target>-<run id>-<attempt>`, restored by `fuzz-corpus-<target>-` prefix). Informational coverage for `jj_output`, `graph_invariants` and `remote_url` follows each burst (~1.7 min/target). Bursts are non-gating, queue rather than cancel, and stop at first crash. Both workflows skip `**.md`/`docs/**`-only changes (no branch rule requires replay, so a skipped run blocks nothing).

**`--build-std` stays off; `rust-src` dropped from CI (measured 2026-12-03, cargo-fuzz 0.13.2, rustc 1.102.0-nightly 2026-11-13, aarch64-apple-darwin).** cargo-fuzz passes `-Zbuild-std` only with `--build-std`/`--careful` (its help comment saying default true is stale), and `cargo fuzz coverage` rejects it (`-Zbuild-std` conflicts with `-Zinstrument-coverage`). Measured one at a time on an otherwise idle Mac (cold build after `cargo clean --manifest-path fuzz/Cargo.toml`, warm rebuild after touching the target `.rs`, 60s burst from committed `seed-*`):

| target | mode | cold | warm | exec/s | init cov/ft | final cov/ft |
|---|---|---|---|---|---|---|
| `jj_output` | plain | 49.4s | 0.75s | 7033 | 826 / 1915 | 2111 / 8375 |
| `jj_output` | `--build-std` | 68s | 1.01s | 5850 | 1081 / 2438 | 2577 / 10501 |
| `remote_url` | plain | 49.7s | 0.74s | 10880 | 173 / 351 | 291 / 1015 |
| `remote_url` | `--build-std` | 68s | 1.32s | 9142 | 287 / 526 | 545 / 2008 |
| `comment_roundtrip` | plain | 55.2s | 0.73s | 7450 | 819 / 973 | 1279 / 5748 |
| `comment_roundtrip` | `--build-std` | 75s | 1.29s | 6702 | 918 / 1177 | 1355 / 5763 |
| `forge_payload` | plain | 47.6s | 3.32s | 7204 | 1030 / 1342 | 2349 / 7028 |
| `forge_payload` | `--build-std` | 107s | 4.25s | 5748 | 1138 / 1513 | 2773 / 8379 |
| `config_load` | plain | 52.1s | 2.41s | 9382 | 886 / 886 | 2795 / 7229 |
| `config_load` | `--build-std` | 118s | 2.57s | 6916 | 1032 / 1032 | 2971 / 7280 |
| `graph_invariants` | plain* | 98s | 2.66s | 4793 | 1675 / 3767 | 3180 / 11421 |
| `graph_invariants` | `--build-std` | 74s | 1.72s | 5491 | 1914 / 4428 | 3750 / 14937 |

\*`graph_invariants` plain ran during peak machine contention (all cores busy). `--build-std` adds ~72.5k std PC guards (~362k→~435k, +20%), inflating `INITED` cov by +99 to +255 on identical seeds; post-seed `cov:` gain is flat/negative on `comment_roundtrip` (+437 vs +460) and `config_load` (+1939 vs +1909), while `remote_url`'s coverage and corpus jump (291→545, 303→690 inputs) explores std UTF-8/Unicode branches. Cost: cold builds +36%–126% (+18–66s) and exec/s −10% to −26% on the 5 uncontended targets; target dir +169 MiB (+36%, 464→633 MiB). Zero crashes found. Dropped `rust-src` from `fuzz.yml` and `fuzz-replay.yml`.

**The burst times its own budget; `-max_total_time` alone would not.** libFuzzer starts `-max_total_time` at process start, so corpus loading eats the budget (a 12k corpus on a runner took ~4.5 min to load). `fuzz/burst.sh` starts timing at `INITED`, sends SIGINT when spent, and maps exit 72 to 0 only when it sent SIGINT. It merges regardless of how the fuzzer ended, preserves committed `seed-*` filenames, and sets `merged=true` so the workflow saves only completed merges. Crashes write to `fuzz/artifacts/<target>/` and exit non-zero; `continue-on-error` lets save/upload run, then "Fail on crashes" fails on `crash-*`/`timeout-*`/`oom-*` or any non-zero exit without one. Checked 2026-09-26 with a planted panic in `remote_url`: exit 77, artifact written, `merged=true`. Runs identically locally (`fuzz/README.md`).

**Nightly history (retired 2026-09-26).** It ran 12 shards (6 targets × 2) at 4h (48 runner-hours/night), cut to 15 min on 2026-09-04. Its last real find was 2026-08-03; in the seven weeks after it found nothing, and corpora saturated by 2026-08-01. Two consecutive nights lost shards to hosted-runner attrition ("runner has received a shutdown signal" 2h19m into `jj_output` shard 1; "lost communication with the server" on `config_load` shard 1) with zero crash artifacts — always check job annotations before triaging a red Fuzz run as a crash. Real bugs landed in a target's first days or after new seeds, which per-push bursts match. An earlier plan to commit the corpus was abandoned to keep the seeds-only policy; cache continuity holds because replay restores count as accesses (read-only across PRs) and >7d idle falls back to grammar seeds. Plateaued targets stay in replay; none are retired.

**Baseline (2026-08-01, 6 targets × 15 min in parallel, local).** ~21.4M executions. Corpus after, from a handful of committed seeds: `graph_invariants` 2430, `jj_output` 2301, `forge_payload` 1897, `config_load` 1310, `comment_roundtrip` 573, `remote_url` 222. Treat those as the saturation baseline — a burst that stops growing a target means change tactics (seed, dictionary, new target) rather than add hours.

`remote_url` is the outlier at 222 and plateaued early, which is expected rather than wrong: `is_shape_preserving` rejects most mutations by design, so the mutator has little room. It is a replay-grade target already; if it ever needs more, the lever is seeding real remote shapes, not runtime.

The sole artifact was a `slow-unit` in `comment_roundtrip` — a **false positive** (~0.03 ms/exec over 2000 idle runs, caused by 18 competing sanitizer processes). Hence CI fails only on `crash-*`/`timeout-*`/`oom-*` and uploads `slow-unit-*`; run targets one at a time for perf signals.

**First real crash from the nightly (2026-08-03).** `graph_invariants` failed on both shards after ~40 minutes, producing 29 distinct inputs that all reached one panic: `traversal.rs` truncated a merge parent's commit id for display with `cid[..cid.len().min(12)]`. `.min(12)` guards a SHORT id but not a MULTI-BYTE one — if byte 12 lands inside a character, Rust panics, so a display truncation became a crash. Fixed by truncating with `chars().take(12)`.

Takeaways: the identical bug existed in `merge/execute.rs` (unreachable here, found by grepping) — **when a fuzzer finds a byte-slice bug, grep the tree for the same shape** (`forge/http.rs`'s `truncate_body` already handled it). Healthy jj emits hex ids, which is why parse boundaries must return errors instead of panicking on arbitrary input.

**Not yet fuzzed, and why.** Revset *construction* (`segment_range` and friends) is where a recent real bug lived, but jj rejects bookmark names containing revset metacharacters (`a|b`, `a&b`, `x(y)` are all refused — verified), so the injection surface is much smaller than it looks; it would need a target that shells out to jj, which no target does today. `src/merge/` and `src/submit/` planning logic is invariant-shaped and would suit a target, but needs stub seams first.
