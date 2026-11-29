# 0037: Dependable operations first, then production-grade distributed storage

Status: proposed

## Context

On 2026-11-29 the lab ran 26.11.53. Three nodes were ready, the `pool` backend was healthy (128 of 128 groups), and
every storage failure test of 0036 had passed. A closer look at the cluster still found problems that are happening
now:

| Problem | Evidence |
| --- | --- |
| A node recovery retries an error that cannot change | `recovery-node-2-33` has failed `release-assignments` 72,940 times since 2026-11-28 13:00, with "specification.is_released: applies to lost nodes only". node-2 came back after being marked lost. Each attempt writes to the store. |
| Live migrations hang with no deadline | `migrate-demo` has sat in `copy-memory`, and `storage-test`'s migration in `announce-addresses`, since 16:07–16:09, with 0 attempts. Both VMs run, but the operations stay open. |
| Healthy nodes are declared lost | 6 recoveries completed after the storage tests ended (27–28 November), and 15 more stopped only because the node renewed its lease in time. A completed recovery fences a node and restarts its VMs. Renewals took more than half the lease 29 times in two days. |
| Controller leadership changes hands constantly | 200–970 handovers a day on each node, already before distributed storage. Each one pauses that controller. |
| A request that can never succeed is accepted | `test1` asked for a root disk copied from an image on `pool`. It was accepted, then stayed pending, with node-2 logging the refusal hundreds of times. |
| Problems are hard to see | Node logs exist only on the lab's serial consoles. There is no way to read a node's log or a VM's console through Amafu. Diagnosing the six storage bugs of 26.11.49–53 took hours for that reason. |
| Finished operations pile up | 30 recovery records, 14 of them failed, and every evacuation ever run stay in the store. |

The lab host itself spends about 15 % of its time stalled on I/O, about 450 small writes and 120 flushes a second
from the stores and heartbeats of three nested nodes. That makes timing problems more likely, but Amafu must
tolerate a slow disk without fencing healthy nodes.

0036 also records a limit that is wrong. It says VMs with network interfaces cannot be live-migrated. They can,
since Cloud Hypervisor v55 (0029). Rolling upgrades are meant to live-migrate running VMs, so the hanging migrations
are a bug in a feature that should work.

## Decision

Work happens in five phases. Each phase has exit criteria that are checked on the lab before the next one starts.
Phase 1 comes first because nothing built on top of a cluster that fences healthy nodes can be called reliable.

### Phase 1: fix what is broken on the cluster now

1. **See inside nodes.**
   - `amafu node logs NODE [--since] [--follow]` reads a node's own log.
   - `amafu vm console VM` reads a VM's serial console.
   - Both go through the API, which forwards to the node over its mutual-TLS identity, and both are audited.
   - Every item below starts by reading the logs this provides.
2. **Operations stop on errors that cannot change.** An `invalid` or `fatal` step error fails the operation and
   records the reason. A `retryable` one backs off, up to 30 s between attempts. A step that fails the same way
   1000 times fails the operation.
3. **Recovery copes with a node that comes back.** Before each step, a recovery checks whether the node renewed
   its lease. If it did, the recovery stops, readmits the node to storage (undoing `revoke-node-on-storage`), and
   ends as `abandoned`, not `failed`. A simulated-world scenario covers a node returning at each step.
4. **Every operation step has a deadline.** A migration that exceeds its deadline is rolled back: the VM stays on
   the source, and the destination is cleaned up. The two migrations hanging today are diagnosed from node logs,
   and the cause is fixed. Live migration of a VM with a distributed volume is tested on the lab, and so is a
   rolling upgrade with VMs running.
5. **No more spurious recoveries.** Each lease lapse on the lab is traced in the node logs: slow store writes, store
   elections, or the control process stalling. Then:
   - lease renewal latency is measured and reported in node status;
   - renewals get headroom proportional to measured store latency;
   - a recovery starts only after the lapse is confirmed by a second observation.
6. **Controller leadership churn.** Find out why singleton leases change hands hundreds of times a day, and bring it
   below 10 handovers per node per day on the lab.
7. **Refuse what cannot work.** Creating a VM or volume from an image on a distributed backend is refused, with a
   clear message, until phase 3 builds it. The dashboard does not offer it.
8. **Housekeeping.**
   - Finished operations are kept for 7 days, failed ones for 30.
   - The three open operations are cancelled.
   - 0036 is corrected about live migration.
   - The unexplained second reboot of node-2 during the 26.11.46 rollout gets boot-slot diagnostics, so it can be
     explained if it happens again.

**Exit criteria:** 7 days on the lab with no completed recovery of a healthy node, no operation older than its
deadline, and no step retried more than 1000 times. A rolling upgrade with VMs running moves them all live. The
storage failure suite (`~/storage-test`) still passes.

### Phase 2: distributed storage you can trust in production

Robustness comes before features. A feature that loses data is worse than a missing one.

1. **Faster failover.** The pause after a failure goes from about 20 s to under 5 s. A primary that cannot get a
   write acknowledged within a short deadline asks the placement controller to demote that copy, with a reason. The
   controller acts on it immediately, guarded against flapping. A one-way partition is decided by the group's
   majority, not by a cluster-wide count.
2. **A volume device that survives its own crash.** It uses ublk's user recovery (`UBLK_F_USER_RECOVERY`), so a
   crashed `volume-device` process is restarted on the same block device. The guest sees a pause, not I/O errors.
   It also gets a sandbox like the VM process.
3. **The disk lifecycle, end to end and tested.**
   - add a disk, and rebalance onto it;
   - drain a disk before removing it;
   - replace a failed disk;
   - remove a node from a pool.

   Each is a command with progress shown as an operation.
4. **Disk health.**
   - SMART data and the latency of every I/O are recorded per disk.
   - A disk much slower than its peers is ejected before it drags its groups down.
   - A degraded pool with no spare failure domain raises an alert, not just a count.
5. **Throttled recovery.** Rebuilds use a bandwidth budget per node, defer to guest I/O, and are marked with DSCP.
   This finishes what 0036 left out.
6. **Format and protocol versioning.**
   - The disk label gets a second copy at the end of the disk, and the extent format a version number.
   - Every message between disks carries a protocol version.
   - A rolling upgrade across a format or protocol change is tested.
7. **Placement at scale.** The placement is split into one object per range of groups, which lifts the 1024-group
   cap, and only the range that changed is written. The store's write budget keeps watching. The quorium requests
   in `docs/upstream` are followed up.
8. **Promotion from compute-only nodes**, through a narrowly checked path in the node API.

**Exit criteria:**
- the storage failure suite passes with a pause of 5 s or less;
- new tests pass: a volume device crash, a slow disk, a full disk, power loss mid-write, replacing a disk, and a
  rolling upgrade with VMs writing;
- a 72-hour soak with continuous writes and random failures loses no acknowledged write.

### Phase 3: the features production users expect

1. **Volumes from images.** Root disks can live on a distributed backend. An image is streamed into a volume once
   per backend, and volumes are cloned from that copy.
2. **Discard and write-zeroes.** The volume device handles them, and extents whose blocks are all discarded are
   freed, so thin volumes shrink again.
3. **Online resize.** Volumes grow while attached.
4. **Snapshots and clones.** Crash-consistent snapshots by copy-on-write of extents, and clones from snapshots.
5. **Backups.** Incremental export of snapshots to object storage, and restore into a new volume.
6. **Per-volume QoS.** IOPS and bandwidth limits with bursts, enforced in the volume device.
7. **Encryption at rest.** A key per volume, wrapped by a cluster key that can come from an external KMS.
8. **Space efficiency.**
   - erasure coding (for example 4+2) for large, cold volumes, with copies kept for small writes;
   - optional compression;
   - device classes (NVMe, SSD, HDD), so a backend can be tied to one class.

**Exit criteria:** each feature has a guide, a CLI and dashboard path, admission checks, and a lab test that
includes failures during the operation itself, for example a node dying during a snapshot or a restore.

### Phase 4: performance

1. **A benchmark suite with recorded baselines:**
   - fio 4 KiB random writes, synchronous, at queue depth 1 and 32;
   - 4 KiB random reads;
   - 1 MiB sequential reads and writes;
   - many volumes at once.

   It runs on real hardware with NVMe disks and at least 25 GbE, not the nested lab.
2. **The data path:**
   - `O_DIRECT` and io_uring in the extent store;
   - a write-ahead journal per disk, so one flush covers many writes;
   - reads served by the nearest up-to-date copy;
   - multiple queues per volume device, matched to the guest's vCPUs;
   - long-lived binary connections between disks if HTTP/2 shows up in profiles.
3. **Targets**, to be confirmed against the first baseline:
   - 4 KiB synchronous writes under 1 ms median and under 3 ms p99 at queue depth 1;
   - reads within 20 % of a local NVMe disk at queue depth 32.

**Exit criteria:** the targets are met, and the benchmark runs before every release to catch regressions.

### Phase 5: operating it

1. A metrics endpoint per node: latency, IOPS, queue depth, recovery progress and time spent degraded, per volume,
   disk and group. Alert rules ship with Amafu.
2. Dashboard storage pages: disk health, groups by state, rebuild progress, and per-volume performance.
3. Runbooks for every storage alert, and for every disk and node lifecycle step.
4. Released disks are erased on request, and every storage administration action is audited.

### Testing throughout

- The lab failure suite runs nightly, and its results are kept.
- The simulated world gains a disk service with in-process peers and injected faults (delays, partitions, slow
  disks, crashes), so placement and protocol races are reproduced deterministically and not only on the lab.
- The protocol messages and the on-disk format are fuzzed.
- Scale and performance need more hardware than the lab offers, at least 5 nodes with real NVMe disks.

## Consequences

- Phase 1 delays new storage features by about a week, but makes every later measurement trustworthy.
- Phases 2 to 5 are several months of work in total. These are rough estimates: phase 2 about 4–6 weeks, phase 3
  about 6–10, phase 4 about 3–4 (partly in parallel), phase 5 about 2–3.
- Erasure coding, compression and encryption change the on-disk format. Phase 2 item 6 must land before any of them.
- Decisions needed from the project owner:
  - hardware for performance and scale testing;
  - the order of the phase 3 features (snapshots and backups, or space efficiency first);
  - whether to wait for quorium's batch fix or carry a patched copy.
