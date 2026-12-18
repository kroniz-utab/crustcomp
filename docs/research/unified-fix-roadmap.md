# Unified fix roadmap: crustcomp + seedcrust

Date: 2026-12-06. **This file replaces the two per-repo roadmaps** as the order of work:
- `crustcomp/docs/research/audit-fix-roadmap.md` (crustcomp #35–#51, soak findings to 6 Dec)
- `seedcrust/docs/research/2026-12-06-audit-fix-roadmap.md` (seedcrust #90, #99–#114, soak gaps G1–G3)

Those two stay as references for the per-issue brief corrections and research links. Where they disagree, this file decides.

Goal: beat SeisComP on every soak metric, with no fix making a current metric worse. Archive completeness comes first.

## 1. Dependency direction

seedcrust is built on crustcomp. The seedcrust workspace compiles crustcomp crates by path (`seedcrust/Cargo.toml:33-36`, `rust/e2e/Cargo.toml:13`):

| crustcomp crate | Used by seedcrust | crustcomp issues that change it |
|---|---|---|
| `crust-ipc` | all plugins, `crust-recordstream` | #44 (frame reads), #39/#50 (transport) |
| `crust-plugin-sdk` | seedcrust, crustarc, crust-fdsnws, crust-watcher | #38, #39 (lifecycle) |
| `crust-inventory` | seedcrust, crustarc, crust-fdsnws, crust-watcher | #47 (merge index) |
| `crust-config` | workspace | #42, #43 |
| `crust-marketplace` | e2e tests | #36, #41, #45, #49 |
| supervisor (`cmd_supervisor.rs`) | runs every seedcrust plugin | #37, #38, #39, #50, #51 |

Rules that follow from this:
- A crustcomp change to a shared crate merges **first**, and seedcrust is rebuilt and tested against it before the next seedcrust merge.
- seedcrust work that does not touch a shared crate runs in parallel. Nothing in seedcrust waits on crustcomp except where marked **⇐ crustcomp**.
- No seedcrust fix may be done by patching a vendored copy of a crustcomp crate.

## 2. Contradictions between the two roadmaps, resolved

| # | Topic | crustcomp roadmap | seedcrust roadmap | Decision |
|---|---|---|---|---|
| K1 | Ring size vs seedcrust heap | Grow ring to 2–4 GiB (interim 1 GiB) | Shrink the ring index (G2) | **Don't grow at all yet.** The 4 Dec loss came from crustarc stalling plus backfill starvation, not from size alone. Fix the stall (S4) and make loss visible (S2) first. Grow only if the S2 counter still shows overruns, and only after index compaction (R2). The interim 1 GiB step is deleted: it adds ~300 MiB heap and doubles the G2 gap. |
| K2 | Biggest disk writer (G1) | `crust-fdsnws` index churn (post-5 Dec) | crustarc state-file fsync (soak to 1 Dec) | The soak numbers are stale: 5 Dec config already raised `state_interval` to 150,000 and sync to 120 s. **fdsnws index batching is the first disk fix.** Re-measure crustarc after; touch its fsync only if it is still >1.5× `slarchive`. |
| K3 | crustarc fsync frequency (D4) | Avoid cutting it while the ring is small | Cut it to reduce writes | One rule for both: **checkpoint age ≤ half the ring's retention** (today 7 min → ≤ 3.5 min; 150,000 records ≈ 136 s passes). |
| K4 | seedcrust #101 | Safe alone, not the crustarc fix | Wave 1 | Ship in wave 1. Ring identity (S3) reuses its "fall back to oldest" path, so #101 goes first. |
| K5 | Duplicates after replay (bench note T2) | Dedup on (stream, start) | — | **Deleted.** Duplicates only happen with a manual crustarc state reset. S3 removes the need for any manual reset. |
| K6 | fdsnws index batching vs ring | Only after the ring grows | — | Replaced by a rule: **index lag ≤ half the ring's retention** (≤ 60 s is plenty). Batching no longer waits for K1. |
| K7 | `io_timeout_secs` | Raise to 120–300 | #103/#107 harden against slow clients | Raise to **120** now (not 300). **Revert to 60** once S4 decoupling lands, so the stopgap doesn't weaken slow-client limits. |
| K8 | #100 station cap | "Check config" | Configurable, default 10,000 | `max_station_slots`, default 10,000, test with 1,147 stations. |
| K9 | #107 per-IP cap | Exempt loopback | Exempt loopback, `0` = off | Same. Decrement via RAII guard. |
| K10 | #39 stopping state and two writers | Draining state in supervisor | — | Keep the corrected #39 brief **and** add S0 (single-writer lock in seedcrust). Either one alone leaves a gap. |

## 3. Rules for every PR (both repos)

1. **Compat gate (new).** A crustcomp PR touching `crates/` passes only if `cargo test --workspace` in seedcrust passes against it. Add this as a crustcomp CI job (or a pre-merge script) before Phase 1 starts.
2. **Perf gate.** A PR touching ingest, the ring, the session loop, the accept loop, or the supervisor's spawn/stop path runs acq-p1 and acq-p2 A/B against `acq-*-20261204` (`b99d66e`). Median of 3: p99, throughput, write I/O and write ops at most 5% worse; no new `FAIL_INTEGRITY`.
3. **No blocking under shared locks.** No sleep, limit check or `.await` while holding the ring, registry, driver or supervisor state lock.
4. **Caps are configurable,** `0` = off where safe, defaults that can't refuse a real deployment (≥ 1,147 stations, loopback clients).
5. **Retention rules:** crustarc checkpoint age and fdsnws index lag each ≤ half the ring's retention (K3, K6).

## 4. The roadmap

### Phase 0: this week, config and measurement only (both repos, no code)
- **O1** seedcrust `server.io_timeout_secs` 30 → 120 (K7).
- **O2** `crust-fdsnws` at low I/O priority (`IOWeight=` or `ionice -c3`, `nice 19`). Never start it together with an ingest restart.
- **O3** Keep the 5 Dec crustarc config (sync 120 s, `buffer_blocks=256`, `state_interval=150000`).
- **O4** Freeze: no ring resize, no `ring.bin` delete, no ring in `/dev/shm`.
- **M1** Heap-profile seedcrust on a soak-sized ring (G2). Decides whether R2 is needed.
- **M2** Pull crust-watcher HELLO failure logs (G3). Decides whether R4 is needed.
- **M3** Per-process write attribution after the 5 Dec change (replaces the seedcrust G1 sync-mode A/B, which the soak already answered).
- **M4** SeisComP SeedLink buffer depth on simora (`du -sh /opt/seiscomp/var/lib/seedlink/buffer`). Sets the R3 target.

### Phase 0.5: loss visibility, then a go/no-go decision (started 2026-12-06)
- **S2 was pulled forward from Phase 2:** seedcrust #115 / PR #116, deployed to production on 2026-12-06. It adds a WARN with the message `ring_loss` and the fields `kind`, `skipped` and `total`. It changes logging only, not which packets are sent, dropped or checkpointed.
- **Phase 0 status:** O1 done (`io_timeout_secs = 120`). O2 only partly possible: `sda` uses the `deadline` I/O scheduler, so `ionice` has no effect, and there is no root for cgroups. `crust-fdsnws` was reniced to 19 (CPU only). O3 and O4 are held. M4: SeisComP keeps 20×1,000 records per station, about 6.5 h each, against seedcrust's ~7 min. M1 is only partly done (smaps baseline, no heap profile).
- **Monitoring:** `/var/tmp/soak-s2` on the production host until 2026-12-11. Baseline is `/var/tmp/soak-v2` (13.6 h before the deploy: HELLO 98.65%, worse than the soak's 99.72%).
- **Go/no-go after 3 days or more:** 0 `ring_loss` events → hold S3 and S4. Any `client_lapped` or `request_older_than_ring` event → do S3, then S4.

### Phase 1: crustcomp foundation (merge first; seedcrust consumes)
- **X0** Compat gate (rule 1). Prerequisite for everything below.
- **Lane B, supervisor, in order:** #37 → #38 → #39 (corrected brief: draining state that `poll_child_exit` and `terminate_if_unresponsive` act on) → #50.
  - #38: spawn plugins only from the supervisor main thread; confirm `Restart=on-failure`. Accepted trade-off: plugins stop with the supervisor.
- **Lane D, shared crates, any order, each through X0:**
  - #44 `crust-ipc` frame reads (`rustls-pemfile` → `rustls` PEM API).
  - #45 manifest parser, no `deny_unknown_fields`. **Add seedcrust's real `plugin.toml` files as test fixtures.**
  - #47 `crust-inventory` merge index, kept for the whole directory merge, first-seen wins. Run seedcrust's crust-fdsnws station tests through X0.
- **Lane A, marketplace:** #36 → #41 → #49. #41 merges before #38 (both edit `manifest.rs`).
- **Lane C, config:** #43 → #42.
- **Stays closed:** #48.

### Phase 2: stop the data loss (seedcrust; parallel with Phase 1 except where marked)
Ring code, in this order:
- **S0 (new)** Single-writer lock: seedcrust takes an exclusive `flock` on `ring.bin` and the SHM file at open and exits with a clear error if held. Small. Guards against two writers whatever the supervisor does (K10).
- **S1** #101 v4 `DATA` past `next_seq` falls back to oldest.
- **S2** Loss visibility: server reports when a request is older than the ring (`ringbuffer.rs:422`, `server.rs:761`); client counts sequence gaps, logs WARN, exports a counter; promote `client.rs:870` above debug.
- **S3** Ring identity (epoch in `ring.bin`). On an epoch change the client resets `last_seq` and resumes from oldest via S1. Removes the T1 "silent week" trap and any need for manual state reset.
- **S4** crustarc decoupling: socket/SHM reader in its own task with a bounded queue; keep reading SHM during backfill (`client.rs:768-782`, `crustarc/src/stream.rs:322`, `:482`). Perf gate. **Then revert O1 to 60.**
- **S5** #113 v3 wrap. **S6** #109 no driver restart on unchanged config **⇐ crustcomp #39** (reload exercises the stop path).

Same phase, other lanes (security bugs anyone can hit):
- #100 (amended, K8), #114, #102 (D2: `503` + `Retry-After` before headers).

### Phase 3: disk writes and wait (W2, W3)
- **D1** #90 index purge races, then **D2** fdsnws index batching: one transaction per sweep, longer debounce than 200 ms, larger `wal_autocheckpoint`, throttled first scan. Lag cap per rule 5. Same files, so #90 first.
- **D3** `availability.db` (and later the ring) to `sdb`. btrfs `commit=` vs ext4 for `/data`: human decision.
- **D4** Re-measure crustarc. Only if still > 1.5× `slarchive`: reduce state-file fsync within rule 5.

### Phase 4: heap and ring (G2, W5), measurement-gated
- **R1** #108 filtered ring read, bounded scan per lock hold. Perf gate.
- **R2** Ring index compaction (intern IDs, fixed-size `RingIndexEntry`). Only if M1 confirms the index dominates. After R1 (same read path).
- **R3** Ring resize on `sdb`: only if the S2 counter shows overruns in a post-S4 soak. Size from M4. Requires S3 and R2.
- **R4** Move ring appends off tokio workers: only if M2 ties HELLO failures to worker stalls.

### Phase 5: remaining hardening (both repos)
- seedcrust: #103 (async delay in the failing session only), #106 (check whether crust-watcher reads `INFO CONNECTIONS` from another host first), #107 (K9, perf gate), #104 → #110, #111, new `AUTH` line-length issue (D1: allow ~8 KiB for `AUTH` only).
- Human decisions: crustcomp #40, #46, #51; seedcrust #105, #112.
  - **#51 env allowlist must pass what seedcrust reads:** `RUST_LOG`, `CRUSTCOMP_*`, `CRUST_WATCHER_*`, `LIBSLINK_CA_CERT_PATH`, `LIBSLINK_CA_CERT_FILE`, `LIBMSEED_LEAPSECOND_FILE`, `SLMON_ORACLE_DIR`, plus `TZ`, `LANG`, proxy variables. Otherwise it breaks ingest and TLS.

### Phase 6: prove it
72-hour soak **with a SeisComP baseline**, plus acq-p1/p2 with `seiscomp-acqui` cells. Pass: completeness ≥ 99.9% of SeisComP per day (SDS parity), S2 loss counter 0, and RAM, CPU, disk writes, disk wait and HELLO success all at or better than SeisComP.

## 5. What changed from the two roadmaps

**Deleted**
- Interim 1 GiB ring grow (K1).
- seedcrust G1 `sync_mode` / `state_interval` A/B as the first disk fix (K2; the soak already ran `buffered`, and 5 Dec config already raised the interval).
- Dedup-on-replay for #101 (K5).
- "Batch fdsnws only after the ring grows" (K6, replaced by the lag rule).
- `io_timeout` 300 s (K7).

**Added**
- X0 cross-repo compat gate.
- S0 single-writer lock on the ring.
- seedcrust `plugin.toml` fixtures for #45.
- The env list #51 must keep.
- O1 revert after S4.
- Measurement gates M1–M4 in front of R2, R3, R4 and D4.
- #90 before fdsnws batching (same files); S6 after crustcomp #39.

## 6. Pending tracker actions (not done)
- Issues to file in seedcrust: S0, S2, S3, S4, D2, `AUTH` line length; G2/G3 as `needs-info` until M1/M2.
- Issue to file in crustcomp: X0.
- Brief amendments to post: seedcrust #100, #103, #106, #107, #108; crustcomp #45 (fixtures), #51 (env list).
