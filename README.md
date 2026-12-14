# Tauminus engineering handoff · 14 December 2026

Work is paused. This branch stores review material only. The source checkout for the experiments is [f23f90ac](https://github.com/KKloudTarus/tauminus/commit/f23f90acfdab208452819e202c17e03ca8b3d679). Upstream [ab4c409c](https://github.com/KKloudTarus/tauminus/commit/ab4c409ce5779b6a0b2e66a00884789052830cf1) adds [#937](https://github.com/KKloudTarus/tauminus/pull/937) in the desktop helper test. No full suite was run on the new tip.

Download the relevant patches, then use `git apply --check` and `git apply` in a clean source checkout at the pinned base. Each section starts from a fresh base. The patches preserve the original draft's contributions where indicated.

## tmux and input delivery

[Draft #932](https://github.com/KKloudTarus/tauminus/pull/932) for [#926](https://github.com/KKloudTarus/tauminus/issues/926) is still failing under load. The [integration patch](932-integration.patch) combines [239fcebf](https://github.com/KKloudTarus/tauminus/commit/239fcebf054ab84a1f36d38a175ab1d3e693f6e0) with the base, preserving the [#917](https://github.com/KKloudTarus/tauminus/pull/917) detach implementation and regressions. The results below describe local integrations.

| Ubuntu 24.04, tmux 3.4, 1 CPU, 4 test threads | Passed across three rounds | Failures |
| --- | --- | --- |
| Base | 23/24 | One swap ordering |
| Integration | 20/24 | One swap ordering and three redraws |
| Integration plus [ordering patch](932-ordering.patch) | 21/24 | Three redraws |

The ordering patch adds deterministic coverage for listings and refusals between swaps. Both tests passed in five consecutive pairs. Formatting and Clippy passed on this variant. Keep the exhaustive swap test. Passing three rounds does not establish long-run stability.

The [second redraw proposal](932-redraw-v2.patch) also applies after the integration patch. **It has not run on Linux.** The previous amendment passed 9/9 isolated checks on 3.4 and 0/9 on 3.8a. At width 1 a complete redraw could lack the expected cursor transitions. Check the new proposal at widths 80, 23, 10, 2 and 1 on both versions, alone and under load. Keep the original assertions and confirm the actual test binary contains the new cases. The two opt-in paste tests failed on both original builds with 3.4 and passed on both with 3.8a.

For an independent reproduction, apply either [the test alone](932-write-red.patch) or [the draft's complete ports.rs change](932-write-green.patch) to the base, separately from the integration. Run `cargo test --locked -p tauminus-app --lib a_complete_send_frees_its_session_before_the_caller_hears`. Immediate follow-up reservation succeeded 0/3 times on the control and 3/3 with the change. All ten neighboring cases passed on each build. Review the production change separately from the timing tests.

## Reviewed prompts

[Issue #851](https://github.com/KKloudTarus/tauminus/issues/851) has the desktop refresh from [#938](https://github.com/KKloudTarus/tauminus/pull/938) at [f23f90ac](https://github.com/KKloudTarus/tauminus/commit/f23f90acfdab208452819e202c17e03ca8b3d679). The [selection experiment](851-selection.patch) adds Unix test code only. Real Git and simulated SSH/runtime covered two or three distinct checkouts, review order, cancellation, duplicate and stale targets, and grants. The two filters passed 12 and 5 cases respectively. Clippy passed.

The separate [live fixture](https://github.com/KKloudTarus/tauminus/blob/f23f90acfdab208452819e202c17e03ca8b3d679/crates/tauminus-guard/tests/demo_m5/run_workers.rs#L178-L191) started five Supervised processes through loopback SSH and tmux in 36.89 s. They shared a checkout and used a fixture CLI. Coordinate with the [parent work](https://github.com/KKloudTarus/tauminus/issues/689) before implementing 26-R3. Verify edited prompt delivery, revocation and cancellation, a first-turn receipt per checkout, matching Compare results and an unchanged parent.

## Session load

[Issue #798](https://github.com/KKloudTarus/tauminus/issues/798) has the warning links from [#940](https://github.com/KKloudTarus/tauminus/pull/940) at [de068838](https://github.com/KKloudTarus/tauminus/commit/de0688380d6dffc5b453727b693e37a3d99ff9cd). Keep the [clock experiment](798-clock.patch) and [its tests](798-clock-tests.patch) out of the release. The Linux diagnostic used an rlib-only build with desktop opt-level 1 and 16 codegen units. A used the base. B changed only AgentsRegion.tsx.

| Run | Loaded backend MiB | Combined idle CPU | Status p95 |
| --- | ---: | ---: | ---: |
| A | 205.38 | 1.250% | 25.92 ms |
| B | 201.98 | 1.250% | 31.93 ms |
| B again | 201.91 | 1.350% | 28.26 ms |
| A again | 202.01 | 1.400% | 24.84 ms |

All four runs preserved 64 attached sessions, 500 detached records, 20 SSH links, 20 journal readers and both 65th-stream refusals. The apparent improvement is smaller than control variation. A separate profile of A measured 188.72 MiB with one tab and 205.36 MiB under load, 1.183% combined idle CPU over 60 s and 29.24 ms p95. Profile mapped pages and idle WebKit work separately, then verify on the release build against the original limits of <128 MiB and <1% of one core.

## Dependency update

[PR #922](https://github.com/KKloudTarus/tauminus/pull/922) has a [two-parent resolution](https://github.com/Auzema/tauminus/commit/ab236c4c1b5e4a4f360d151a4b0575f7e78124d1) joining the [#942](https://github.com/KKloudTarus/tauminus/pull/942) result dcd9155f and [#943](https://github.com/KKloudTarus/tauminus/pull/943) at 876158ac. Keep both parents. The resolution preserves 13 updated package rows and the six-column inventory. Merging it with f23f90ac produced tree `3538debe9d3190f5104fea820766f06caf948788`. Frozen install, production audit, both TypeScript checks, 44 PaneTree tests, five Chromium list tests, cargo-deny (53 warnings) and REUSE (2,090 files) passed on that integration. A Git merge check against ab4c409c produced tree `45ce155619e0165748a3cc8fc73cdefcd85b87ea` with only the #937 file changed. Recheck the bot tip before integrating and run full CI.

## Installer and final cleanup

- [Draft #944](https://github.com/KKloudTarus/tauminus/pull/944) for [#928](https://github.com/KKloudTarus/tauminus/issues/928) remains at [fd9ff5f0](https://github.com/KKloudTarus/tauminus/commit/fd9ff5f0194d181cae210e619d175da81c2c014c). The focused suites passed 263 application and 7 domain tests. The prior full run stopped at the helper lint. Workspace Clippy passed separately with the #937 file overlaid. Update the branch against main and verify full CI before review.
- [Issue #230](https://github.com/KKloudTarus/tauminus/issues/230) includes [#914](https://github.com/KKloudTarus/tauminus/pull/914) at [81e80482](https://github.com/KKloudTarus/tauminus/commit/81e80482ab0827651911b202186e67a37a0dace1). The f23f90ac deletion scan found zero hits and seven isolated fixtures passed. The [roadmap](https://github.com/KKloudTarus/tauminus/blob/ab4c409ce5779b6a0b2e66a00884789052830cf1/docs/roadmap.md) still calls for a comparison audit. Recheck that audit against the final revision before changing completion status.
