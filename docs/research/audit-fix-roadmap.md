# Fix roadmap: beat SeisComP on the soak test, without regressions

> **Superseded for ordering by [unified-fix-roadmap.md](unified-fix-roadmap.md)** (2026-12-06), which merges this roadmap with the seedcrust one and resolves their conflicts. Keep this file for the brief corrections and research links.

Last updated 2026-12-06. This roadmap covers two kinds of work:
- **Soak findings.** These decide whether CrustComP + seedcrust actually beat SeisComP. The analysis is in `crustcomp-bench/docs/research/soak-gap-priorities.md`.
- **Audit issues for this repo** (#36–#50). They are about security and correctness, and the research found that none of them changes the soak numbers.

Goal: be better than SeisComP on **every** soak metric. Today CrustComP wins clearly on RAM, CPU, swap, memory leaks and median HELLO latency. It loses badly on **archive completeness**, and it is worse on disk writes and disk wait time. Losing data is the system failing at its job, so completeness comes first, and nothing below may make it worse.

## Scorecard

| Metric | CrustComP vs SeisComP | Status |
|---|---|---|
| Private RAM per 1000 streams | 170 vs 626 MiB | ✅ 3.7× better |
| Core CPU (ingest + archive) per 1000 streams | 9.7 % vs 21.9 % of a core | ✅ 2.3× better (only 1.3× with `crust-fdsnws`) |
| Swap, memory leaks | 0 / none, vs 235 MiB / +0.39 MiB/h | ✅ |
| HELLO round trip, median | 0.34 vs 0.60 ms | ✅ |
| **Archive completeness** | 4 Dec, 05–20 UTC: 85.7 % lost. Best day: 95.9 % of SeisComP's records | ❌ **critical** |
| Disk writes from the stack's own processes | ~3.7 vs ~1.0 MB/s | ❌ 3–4× worse |
| Write wait on `/data` | 171 vs 81–87 ms | ❌ 2× worse |
| HELLO success rate and slow tail | 99.72 %, spikes up to 2 s | ⚠️ small gap |

## Do: in this order

### Step 1: config and ops only (no code, this week)
1. Raise seedcrust `server.io_timeout_secs` from 30 to **120–300**. A slow crustarc flush then no longer gets the backfill connection dropped.
2. Run `crust-fdsnws` at low disk priority: `IOWeight=` in systemd, or `ionice -c3` plus `nice -n 19`. Don't restart it unless needed, because every restart scans the archive again.
3. Keep the crustarc config from 5 Dec (`sync` every 120 s, `buffer_blocks=256`, `state_interval=150000`).

### Step 2: seedcrust code (stops the data loss). None of these has an issue yet.
4. **Make loss visible.** When a request is older than the ring, the server says so instead of quietly starting from the oldest record (`ringbuffer.rs:422`, `server.rs:761`). The client counts sequence jumps and logs them at WARN with a metric. Promote the "OverrunGap already covered" log line (`client.rs:870`) above debug. *Small, very low risk.*
5. **Add a ring identity.** `ring.bin` gets an ID, and when it changes, the client resets its saved `last_seq` instead of dropping every record. **This must land before step 3.** *Medium.*
6. **Decouple crustarc.** Read the socket and SHM in a separate task with a bounded queue, so a slow flush cannot stall reads, and keep reading SHM during a backfill (`client.rs:768-782`, `crustarc/src/stream.rs:322`, `:482`). *Medium.*
7. Existing seedcrust issues that help: **#108** (filter ring packets before copying: less CPU, faster backfill, but limit how many entries it scans per lock hold, per the seedcrust roadmap), **#109** (no driver restart on reload: no gaps on reload), **#113** (no ring replay after the v3 sequence wraps).

### Step 3: bigger buffer and disk layout
8. **Bigger ring on the second disk `sdb`**, only after **both** step 2.5 (ring identity) **and** the seedcrust ring-index compaction (seedcrust roadmap G2) have shipped. Raise `[shm] slot_count` as well. The ring keeps one in-memory `RingIndexEntry` per packet, each with an owned station `String` and a `SourceId` (`ringbuffer.rs:53-65`, `:112`). At an estimated 150–200 B per entry, a 4 GiB ring would carry about 1–1.5 GiB of heap and take longer to scan at startup (`scan_recover`). Until the index is compacted, stay around **1 GiB** (about 28 min of data, roughly +300 MiB of heap).
9. Move `availability.db` to `sdb` as well. Decide on btrfs (`commit=` interval) or ext4 for `/data`; this needs a human decision.

### Step 4: `crust-fdsnws` disk churn
10. Batch index updates into one transaction per sweep instead of one per file. Use a longer debounce than 200 ms (`index/watcher.rs:21`) and a larger `wal_autocheckpoint`. Throttle the first full archive scan. *Medium. See the warning on index lag below.*

### Step 5: this repo's audit issues (security and correctness)
These don't change the soak numbers, but should land before production hardening. Four lanes that can run in parallel; within a lane, go in order:

```
Lane A  marketplace     #36 (S) → #41 (S–M) → #49 (S)
Lane B  supervisor      #37 (S) → #38 (S–M) → #39 (M) → #50 (S)
Lane C  config/import   #43 (S) → #42 (M)
Lane D  perf/deps       #44 (S)   #45 (S)   #47 (M)      (any order)
```

- **Lane A first:** #36 is the only finding that runs unverified code, and #37 (lane B) is the only "must fix" quality finding.
- **Lane B runs in order** because all four issues edit `cmd_supervisor.rs`. #50 is blocked by #39 on GitHub.
- **Shared file:** #41 and #38 both edit `crust-marketplace/src/manifest.rs`. Merge #41 first.
- **Not a speed fix:** #44 touches only supervisor control messages, not waveform data.

### Step 6: measure again
**Performance gate on every PR, taken from the seedcrust roadmap:** any PR that touches the ingest path, the ring, the session loop or the accept loop includes an acq-p1/acq-p2 before/after run against the `acq-*-20261204` baseline. It passes when p99, throughput and write I/O are at most 5 % worse and there are no new integrity failures. No sleeping or limit checks while holding a shared lock. Every new cap has a config key and a default that cannot refuse a real deployment.

11. Re-run the 72-hour soak. Add the backfill loss counter from step 2.4 to the metrics, and compare SDS parity per day. It counts as better than SeisComP only when completeness is ≥ 99.9 % **and** RAM, CPU and disk are no worse than in the table above.

## Avoid: changes that make things worse

| ⚠️ Don't | Why | Do instead |
|---|---|---|
| **Resize the ring by deleting `ring.bin`** (the method in the seedcrust config docs) before the ring identity fix (step 2.5) | Sequence numbers restart at 1. crustarc drops every record numbered at or below its saved `last_seq`, about 679 M, on both the live SHM path (`client.rs:942-949`; the SHM sequence is the ring sequence, `shm.rs:45`) and the backfill path (`client.rs:1689`). **Archiving stops silently for about a week.** | Ship step 2.5 first. Or resize during a planned stop and reset crustarc's state, accepting the gap. Test on staging first. |
| Put a 2–4 GiB ring in `/dev/shm` | Adds 2–4 GiB of RAM and eats into the RAM advantage | Put it on `sdb` |
| **Grow the ring before compacting its index** (seedcrust G2) | The in-memory index grows with the ring: about 1–1.5 GiB of heap at 4 GiB. seedcrust's heap, already 3× SeedLink's (307 vs 100 MiB), would get much worse | Compact the index first (intern IDs, fixed-size entries), or stop at about 1 GiB |
| Merge seedcrust **#107** with `connections_per_ip = 20` as is | crustarc's backfill, crust-watcher, `crust-fdsnws` and monitoring probes all connect from 127.0.0.1. The cap can refuse the backfill connection, which means more data loss | Use the amended brief from the seedcrust roadmap: exempt loopback, `0` means no limit, plus a performance gate |
| Expect seedcrust **#101** to fix crustarc | It is safe on its own and helps outside clients, but crustarc still drops the lower sequence numbers after a ring reset (T1) | Keep it in seedcrust wave 1, but don't count it as a fix for crustarc. The ring identity (step 2.5) does that |
| Merge seedcrust **#100** with a 1,000-slot cap | The soak config has **1,147 stations**, so a downstream SeisComP mirroring all of them in one session would be refused | Use the amended brief: a configurable `max_station_slots`, default 10,000, with a 1,147-station test |
| Cut how often crustarc fsyncs its state file (seedcrust G1, decision D4) while the ring is still small | After a crash, crustarc resumes from an older checkpoint. If the checkpoint is older than the ring holds (7 min today), the gap is skipped silently | Keep the checkpoint interval well below the ring's retention, and land step 2.4 first so any loss shows up |
| Batch `crust-fdsnws` index updates (step 4) before the ring fix | Availability lags. If the lag outlasts the ring (7 minutes today), recent dataselect requests may miss data | Do step 3 first, and keep the index lag well below the ring's retention |
| Implement **#39** the way its original brief says | Marking a plugin `Stopped` means it is never SIGKILLed or reaped, so it can be started twice, and two writers on one SHM ring corrupt it | Use the corrected brief: a draining state that `poll_child_exit` and `terminate_if_unresponsive` act on |
| Implement **#38** without thinking it through | Today plugins keep ingesting if the supervisor dies. After the fix they die with it, and ingest stops until systemd restarts the supervisor. The signal also fires when the spawning *thread* exits | Spawn plugins only from the supervisor's main thread, and check that `Restart=on-failure` is set. The trade-off is acceptable, but make it deliberately |
| Implement **#51** (plugin environment allowlist) with no migration note | A plugin that needs proxy or timezone variables stops ingesting | Leave it as a human decision, with an announcement |
| Re-open **#48** (escape `$` in the systemd program path) | Tested on systemd 259: systemd does not expand `$` there, so escaping would break units whose binary path contains `$` | Leave it closed |
| Restart `crust-fdsnws` while busy, or install it alongside an ingest restart | Its first full scan read 224 GiB, saturated the disk, and set off the 4 Dec loss | Restart ingest first, wait for the backfill to finish, then start heavy I/O jobs at low priority |

## Cross-check with the seedcrust roadmap

The seedcrust roadmap is `seedcrust/docs/research/2026-12-06-audit-fix-roadmap.md` (#90 and #99–#114, plus soak gaps G1–G3). The two roadmaps touch different issues; this is where they meet.

| Topic | seedcrust roadmap | This roadmap | Resolution |
|---|---|---|---|
| Soak data used | 4-day soak only (to 1 Dec) | 4-day soak **plus** post-deploy investigations (4–6 Dec) | The 4 Dec loss of 85.7 % of records is **missing from the seedcrust roadmap**. It needs a wave before its wave 1: loss visibility, ring identity, crustarc decoupling, `io_timeout` |
| Disk writes (G1) | crustarc writes 7× slarchive (3,675 KiB/s); suspects the state-file fsync | After the 5 Dec config change crustarc writes 0.9–1.0 MiB/s. The biggest writer is now `crust-fdsnws` at 1.6–1.8 MiB/s, then btrfs overhead (about 3×) | G1 is smaller than the soak showed. Make `crust-fdsnws` index batching the first disk fix, and measure the state-file fsync second |
| seedcrust heap (G2) | Compact the ring index | Grow the ring | **Conflict.** Compact first, then grow (see the "Avoid" table) |
| HELLO (G3) | Cause unknown; pull the logs | Likely cause: the accept loop shares tokio workers with mmap appends and page faults | Pull the logs first. A bigger ring on disk can make the tail worse, so measure it in the step 6 soak |
| #100 | Cap configurable, default 10,000 (soak has 1,147 stations) | Said "check the config" | Use the seedcrust amendment |
| #107 | Exempt loopback, `0` means no limit | Exempt loopback | The same |
| #101 | Wave 1, fall back to oldest | Said "don't ship alone" | Ship it in wave 1. It just isn't the crustarc fix |
| #108 | Bound the scan per lock hold, performance gate | Listed as helpful | Use the seedcrust amendment |
| Performance gate | acq-p1/p2 A/B, ≤ 5 % worse | none | Adopted in step 6 |
| Verifying the goal | Re-run the soak with a SeisComP baseline | Same, plus SDS parity and a backfill loss counter | Combine them |

**Combined order for the seedcrust ring code** (seedcrust lane B): #101 → #113 → loss visibility (step 2.4) → ring identity (step 2.5) → #108 → ring-index compaction (G2) → ring resize (step 3.8). crustarc decoupling (step 2.6) and seedcrust lane F (G1) both change `plugins/crustarc/src/stream.rs`, so they go one after the other: decoupling first, then any change to the sync defaults.

## Brief corrections (verified at `bcc4141`, posted on each issue)

| Issue | Correction |
|---|---|
| **#48** | Not a bug. Closed. See the "Avoid" table. |
| **#39** | Needs a draining state. `poll_child_exit` and `terminate_if_unresponsive` only act on `Running` plugins (`cmd_supervisor.rs:1606`, `:1806`). |
| **#38** | Use a separate `validate_plugin_name`, not `validate_identifier` (which is generic and also used by remove and disable). Guard the `PR_SET_PDEATHSIG` race by comparing `getppid()` with the parent PID taken before spawning. |
| **#41** | Also validate catalog `entry.name` in `search_plugins` and escape the `InvalidIdentifier` message. Escape control characters only, so non-ASCII text is unchanged. |
| **#42** | Check whether source and destination are the same file (device and inode) before the keep-existing check. Skip FIFOs (`O_NONBLOCK` plus `fstat`). |
| **#43** | Unit-test the foreign-owner check through a small `verify_dir_owner` function. |
| **#45** | No `deny_unknown_fields`; real manifests contain extra keys. |
| **#47** | Keep one index for the whole directory merge, keep the first-seen-wins rule (not SeisComP's overwrite), and keep `find_station`'s tie-breaking. |

## Research notes

| Note | Covers |
|---|---|
| `crustcomp-bench/docs/research/soak-gap-priorities.md` | Soak scorecard, root causes, the do and avoid lists |
| `crustcomp-bench/docs/research/postdeploy-*.md` | The 4 Dec data loss, disk I/O, RAM and CPU, HELLO latency |
| [marketplace-target-and-output-hardening.md](marketplace-target-and-output-hardening.md) | #36, #41, #49 |
| [supervisor-lifecycle-hardening.md](supervisor-lifecycle-hardening.md) | #37, #38, #39, #50 |
| [import-config-and-systemd-hardening.md](import-config-and-systemd-hardening.md) | #42, #43, #48 |
| [ipc-toml-inventory-performance.md](ipc-toml-inventory-performance.md) | #44, #45, #47 |

## Not verified yet

- SeisComP's per-station SeedLink buffer depth. Check on simora with `du -sh /opt/seiscomp/var/lib/seedlink/buffer`.
- Whether the ring resize trap can be avoided without a manual state reset. Needs a staging test.
- The mechanism behind the HELLO slow tail (not profiled), and how much btrfs costs compared with ext4 (needs an A/B test).
