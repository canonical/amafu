# 0036: A built-in distributed block store, written in Rust

Status: accepted for milestone 7 (copies only; see "Built so far")

## Context

Amafu's replicated storage today is external: an SPDK target over NVMe/TCP, or a Ceph cluster. Ceph is heavy to run
next to the platform, and it fits poorly into an architecture whose consensus, leases, fencing and VM data path are
all Rust. Operators should be able to give Amafu the disks in their compute nodes and get highly available volumes
without running anything else.

What Amafu already has, and this design reuses:

- **quorium** for consistent metadata, with leadership hand-off and graceful shutdown (0034).
- **Node leases with fencing tokens and a watchdog** (0018). Every write a node makes can carry a token that a newer
  lease invalidates.
- **The storage provider and attacher contracts** (0014, 0023). A provider creates, deletes and exports volumes, and
  an attacher turns an exported volume into a block device that the VM sees as a disk.
- **Zones on nodes**, which already spread upgrades and placement.

## Decision

- **A storage backend of a new type, `distributed`, ships with Amafu.** It is built from whole disks in compute nodes,
  chosen when the backend is created from an inventory every node reports.
- **The backend takes ownership of its disks.** It writes an Amafu superblock to each one and keeps data on the raw
  device. There is no filesystem, LVM or kernel module underneath.
- **At least three failure domains.** The backend refuses to start with fewer than three. A failure domain is a zone
  when the cluster has zones, otherwise a node.
- **Every piece of an extent sits in a different failure domain.** That holds for every copy, or for every data and
  parity piece once erasure coding exists.
- **Durability is the backend's policy:** three copies by default, erasure coding (`2+1`, `4+2`, `8+3`, …) once the
  cluster has enough failure domains. Changing the policy re-encodes existing data in the background.
- **Volumes are cut into 4 MiB extents.** Extents are grouped into a fixed number of placement groups per backend, and
  each placement group has a primary that orders its writes.
- **Metadata lives in quorium:** which disks a placement group uses, and its epoch. Placement-group epochs and node
  fencing tokens decide which writes a disk accepts. A partitioned node can never overwrite newer data, and two
  primaries never coexist in one epoch.
- **The VM's data path is a `ublk` device.** A Rust process on the VM's node presents `/dev/ublkbN`, so the attacher
  contract stays "return a block device path" and nothing in the hypervisor changes. vhost-user-blk is a later
  optimisation that skips the kernel.
- **Correctness comes before features:** first three copies with recovery and scrubbing, then snapshots and clones,
  then erasure coding, then compression.

## Architecture

### Layers

```
domain        amafu-domain       BlockDevice kind, the distributed backend specification, durability policy
pure core     amafu-blockstore   extents, placement groups, placement, epochs, recovery plans: no I/O at all
interfaces    amafu-interfaces   DiskProbe, ExtentStore, ExtentPeers, BlockDeviceExport (traits only)
adapters      amafu-disk-service the extent store on a raw disk and the peer protocol (node side)
              amafu-volume-client the ublk device that turns block I/O into extent reads and writes
controllers   amafu-controllers  inventory, claiming, placement, recovery, provisioning
wiring        amafu-node         starts the roles on compute and core nodes
```

The pure core decides; adapters only carry out. Every rule that keeps data safe (placement, epochs, write quorums,
what to recover first) lives in `amafu-blockstore`, where it can be read in one place and tested without disks,
sockets or time. The layering checker gets a rule for each new crate.

### Domain (`amafu-domain`)

| Type | Kind | Who writes it | Holds |
|---|---|---|---|
| `BlockDevice` | cluster | the node that has it | node, stable `/dev/disk/by-id` path, size, model, serial, rotational, and a `state`: `available`, `unavailable { reason }`, `claimed { backend }`, `failed { reason }` |
| `StorageProviderSpecification::Distributed` | on `StorageBackend` | operators | the chosen devices, the `durability` policy, `placement_groups` (fixed at creation, default 256) |
| `Durability` | value | | `Copies(3)` or `ErasureCoded { data, parity }`, with `pieces()`, `usable_fraction()`, `failure_domains_needed()` |
| `DistributedBackendStatus` | `StorageBackend` status | core members | raw and usable capacity, per-state placement-group counts (`healthy`, `degraded`, `recovering`, `unavailable`), recovery progress |

Validation:
- the devices span at least `durability.failure_domains_needed()` failure domains;
- a device belongs to one backend only;
- `placement_groups` never changes after creation.

### The pure core (`amafu-blockstore`)

The core is made of small modules, each with one idea:

- `extent.rs`: `ExtentAddress { volume, index }`, and the offset arithmetic between a byte range and the extents it
  touches.
- `placement_group.rs`: `PlacementGroupId`, `extent → placement group` by a stable hash, and `PlacementGroup { epoch,
  primary, members }`.
- `placement.rs`: rendezvous hashing of each placement group over the claimed disks, weighted by size, with one
  member per failure domain. The `place` function is the whole placement policy:

  ```rust
  pub fn place(group: PlacementGroupId, disks: &[DiskSlot], durability: Durability) -> Result<Vec<DiskId>, PlacementError>
  ```

- `epoch.rs`: `Epoch` and the rule a disk applies to every write:

  ```rust
  pub fn accepts(write: &WriteStamp, current: &PlacementGroup, fences: &FenceTable) -> Result<(), Refusal>
  ```

  It refuses a write from an older epoch, from a member that is not this epoch's primary, or from a node whose
  fencing token has been revoked.
- `recovery.rs`: given the current and the wanted membership of each placement group, the moves to make, ordered so
  that the placement groups with the fewest healthy copies recover first.
- `durability.rs`: `Durability`, plus erasure coding later (`reed-solomon-simd`), behind `encode` and
  `reconstruct`.
- `capacity.rs`: usable capacity, near-full (85%) and full (95%) thresholds. A full backend refuses new volumes and
  growth, never existing writes.

### Interfaces (`amafu-interfaces`)

```rust
pub trait DiskProbe {
    fn block_devices(&self) -> Result<Vec<ProbedDevice>, ProbeError>;
}

pub trait ExtentStore {
    async fn read(&self, extent: ExtentAddress, range: ByteRange) -> Result<Bytes, ExtentError>;
    async fn write(&self, stamp: WriteStamp, extent: ExtentAddress, offset: u32, data: Bytes) -> Result<(), ExtentError>;
    async fn extents_of(&self, group: PlacementGroupId) -> Result<Vec<StoredExtent>, ExtentError>;
}

pub trait ExtentPeers {
    fn store_on(&self, disk: DiskId) -> Arc<dyn ExtentStore>;
}
```

The simulated world gets in-memory fakes of all three, with fault injection: a lost disk, a torn write, a slow peer,
a partition.

### Node side (`amafu-disk-service`)

- **Probing:** read `/sys/block` and `/dev/disk/by-id`. Leave out the boot disk, removable media, loop and RAM devices,
  and anything mounted or held. A disk with partitions or filesystem signatures is reported `unavailable` with the
  reason, so nothing with data on it can be chosen.
- **Claiming:** check again that the disk is unused, then write the superblock (cluster ID, backend ID, disk ID, format
  version) at offset 0 and a copy at the end.
- **Extent store:** an allocation bitmap and an extent index kept in a small redb database at the head of the disk.
  Data goes in 4 MiB slots written with O_DIRECT, each with a CRC32C checksum.
- **Peer protocol:** extent reads and writes over TLS with the node identities. Every write carries its `WriteStamp`
  and goes through `epoch::accepts` before it touches the disk.
- **Primary:** the primary of a placement group orders its writes, sends them to the other members, and acknowledges
  only after every current member has. A member that falls behind is removed by the placement controller, which
  starts a new epoch, and is backfilled. It never accepts writes out of order.
- **Scrubbing:** every extent's checksum is checked once a week at low priority. A bad copy is rewritten from a good
  one.

### VM side (`amafu-volume-client`)

- One `ublk` device per attached volume, served by `libublk`. A block request becomes extent operations sent to each
  extent's placement-group primary.
- It caches the placement-group map from quorium and refreshes it whenever a disk answers "newer epoch".
- Exposed through `AttachTarget::Distributed { backend, volume }` and `StorageProtocol::Distributed`, and an attacher
  whose `attach` returns `/dev/ublkbN`.
- For live migration, the destination attaches before the switch-over, and the source detaches after. Both carry the
  same volume lease, and the fencing token of whichever node holds the VM decides who may write. "A volume is
  attached on at most one node" stays the invariant for writes.

### Controllers

| Controller | Runs on | Does |
|---|---|---|
| `BlockDeviceInventory` | every compute node | reports its `BlockDevice` objects and keeps them current |
| `DiskClaim` | the device's node | when a backend lists a device, claims it and marks it `claimed`; when the backend is deleted, wipes the superblock and frees it |
| `Placement` | core singleton | computes each placement group's members from the claimed, healthy disks; starts a new epoch when membership must change; never moves more than a budgeted share of placement groups at once |
| `Recovery` | each disk node | backfills the placement groups it newly joined, reports progress, and tells the placement controller when a member is caught up |
| `DistributedProvider` | where volumes are provisioned | `create` records the volume (thin), `delete` trims its extents in the background, `export_to_node` returns the attach target, and the three fencing calls revoke and readmit node tokens |

A disk that stops answering is `suspect` after its node's lease lapses, and `failed` after a grace period (default 10
minutes). The grace period keeps a rebooting node from triggering a full recovery.

### Command line and dashboard

- `amafu block-device list`: the inventory, grouped by node and zone, with each disk's state and why it can't be
  chosen.
- `amafu storage-backend create <name> --distributed --device node-1:<by-id> … [--durability copies=3|ec=4+2]`
- `amafu storage-backend set-durability <name> ec=4+2`: refused until there are enough failure domains; then the
  background re-encoding shows in the backend's status.
- **Dashboard:** the storage-backend form gains a "Distributed" type with a table of available disks per node. You
  tick the ones to use; the form shows the zone, the resulting usable capacity, and why the button is disabled while
  fewer than three failure domains are chosen.

### Network

Storage traffic is the heaviest on the cluster. A guest write crosses the network up to three times (to the primary,
then to two other copies), and recovering a failed disk moves all of its data. Consensus and node leases run on the
same links, with 2-second and 8-second deadlines.

- **A storage network of its own, optional.** The node configuration and the install description gain a `storage`
  section shaped like `underlay` (interface, address, MTU). Each node publishes its storage address in its status,
  and disk services listen and connect only there. Without the section, storage uses the underlay.
- **Production clusters should have one,** on its own interfaces or at least its own VLAN, with jumbo frames
  (MTU 9000). Storage needs no VXLAN overhead and no route to anything outside the cluster.
- **On a shared underlay, storage yields to consensus:**
  - Disk services mark their packets with DSCP AF21 and quorium's with CS6, so switches that honour DSCP keep
    consensus first.
  - Recovery and scrubbing have a bandwidth budget per node (default 25% of the link speed, configurable per
    backend), and recovery pauses while the store is unsettled.
- **Reads stay local where they can:** a VM reads from a copy on its own node when that copy is current in the
  placement group's epoch, and otherwise from the primary.
- **Encryption:** the peer protocol is mutual TLS with node identities, on any network. Kernel TLS offload can lower
  its cost later.
- **Not in scope yet:** link bonding for the storage network, and RDMA.

### Node image

- The kernel needs `ublk_drv` and io_uring. The VM sandbox keeps refusing io_uring; only the control process uses it.
- The lab VMs get two extra virtual disks each, so the backend can be built and tested on the lab.

## Implementation plan

Each step is a set of small commits and leaves the cluster working.

1. **Domain:**
   - `BlockDevice`, the `distributed` specification, `Durability`;
   - validation, access rules, and feature-level gating (as in 0035).
2. **Storage network:** the `storage` configuration and install-description section, the storage address in node
   status, DSCP marking, and the recovery bandwidth budget in the pure core.
3. **Inventory:**
   - `DiskProbe` and its sysfs adapter, with tests over recorded sysfs trees;
   - `BlockDeviceInventory`;
   - `amafu block-device list` and the dashboard's disk table.
4. **The pure core:**
   - extents, placement groups, placement, epochs, recovery planning, capacity;
   - property tests that every placement keeps one piece per failure domain, stays balanced within 10% by weight, and
     moves only about `1/n` of placement groups when a disk joins.
5. **Claiming:** the superblock format, `DiskClaim`, wiping on delete. Tests show that a disk with data is never
   claimed.
6. **The extent store:** the on-disk format, O_DIRECT I/O and checksums, tested against a file standing in for a disk,
   including torn writes.
7. **The peer protocol and primaries:**
   - replicated writes and placement-group epochs, enforced by `epoch::accepts`;
   - the `Placement` controller.
8. **Recovery and failure detection:**
   - the `Recovery` controller and suspect and failed disks;
   - scrubbing.
9. **The volume client:**
   - `ublk`, the attacher, `DistributedProvider`;
   - live migration and fencing through the existing controllers.
10. **Simulated world:** three to six nodes across zones with fake disks. Fault injection: crash during a write,
   partition of a primary, disk loss during recovery, two placement changes racing. Checked invariants:
   - an acknowledged write is never lost;
   - copies converge;
   - one primary per epoch;
   - every placement keeps one piece per failure domain.
11. **Lab:**
    - add the virtual disks and build a backend on all three nodes;
    - run a VM with a write-verify workload while force-stopping a node;
    - check that the cluster recovers to three copies;
    - roll out an upgrade with the VM running, and see no I/O errors in the guest.
12. **Snapshots and clones:** copy-on-write at extent granularity. Images clone into volumes without copying.
13. **Erasure coding:** `Durability::ErasureCoded`, re-encoding when the policy changes, partial-stripe writes through
    the primary.
14. **Compression:** per-extent LZ4 by default, zstd optional, chosen per backend.

## Built so far

- **Crates:**
  - `amafu-blockstore` holds the pure rules: extents, placement, membership, acceptance, recovery and capacity.
  - `amafu-disk-service` holds every adapter: probing, labels, the extent store, the mutual-TLS server, the peer
    protocol, the extent client, the ublk device, the provider and the attacher.
  - The node wires both up in `distributed_storage.rs`.
  - The controllers live in `amafu-controllers`, behind the `LocalDisks` trait.
- **Durability:** copies only, 2 to 5. Erasure coding and compression are refused with a clear reason until the data
  path implements them.
- **Images and snapshots:** an image is copied into a new distributed volume extent by extent, leaving all-zero
  extents out. qcow2 images with compressed clusters are read directly; images with backing files or encryption are
  refused. Snapshots and clones are described in 0039.
- **Disk I/O:** buffered writes followed by `fdatasync` on every copy, rather than O_DIRECT. Torn writes show up as
  checksum mismatches and are repaired from another copy.
- **Disk names:** nodes have no udev, so a node links `/dev/disk/by-id` names itself, from each disk's WWID, or from
  its bus, model and serial.
- **Compute-only nodes** report their disks and serve extents. They may change a placement only to promote a
  recovered copy in a group whose primary is one of their own disks: every changed group must be exactly one
  recovering member becoming active at the next epoch, and nothing else in the object may change.
- **The volume device process is not sandboxed yet.** A first attempt (cgroup, Landlock and the forbidden-system-call
  filter) stopped the device from starting on 26.11.60 and was reverted; it needs testing on a node before it returns.

### Failures tested on the lab (26.11.53, three nodes, copies=3)

A guest writes checksummed, numbered 4 KiB records to its volume with O_DIRECT and O_DSYNC. A verifier then checks
every block against the writes the guest was told succeeded.

| Failure | What the guest saw | Back to healthy | Acknowledged writes lost |
| --- | --- | --- | --- |
| A node without the VM dies | one pause of about 20 s, then normal latency | about 2 min after the node returns | none |
| Silent corruption of 40 MiB on one disk | nothing; scrubbing repaired all 10 damaged extents | immediately | none |
| The VM's own node dies | VM fenced and restarted on another node within about 2 min | under 1 min after the node returns | none |
| One node's storage traffic is cut, its heartbeats still flow | one pause of about 20 s, no I/O errors | about 1 min after the network heals | none |
| A rolling upgrade of every node | nothing; the VM was stopped beforehand | during the rollout | none |

The pause is the time it takes to declare a copy unreachable (15 s without a heartbeat, or a majority of peers that
cannot reach it), plus one controller pass.

### Failures tested again (26.11.58 and 26.11.59, 2026-11-30)

| Failure | Longest pause, 26.11.53 | 26.11.58 | 26.11.59 | Acknowledged writes lost |
| --- | --- | --- | --- | --- |
| A node without the VM dies | 20.2 s | 16.6 s | 3.9 s | none |
| Silent corruption on one disk | 2.2 s | 2.4 s | not rerun | none |
| The VM's own node dies | 0.5 s after the restart | 1.4 s after the restart | not rerun | none |
| One node's storage and bulk ports are cut | 20.2 s, 1 guest I/O error | 16.1 s, no errors | 3.9 s, no errors | none |
| A disk is added, then another drained, while the guest writes | | | 1.5 s; the drain took 45 s | none |

Peers now report a disk they cannot reach after two missed one-second pings, and the placement demotes it about
2.7 s after the failure. The rest of the 16 s on 26.11.58 came from a write whose primary was the dead disk: it
waited out the 6 s client timeout, then a placement refresh asked the nodes one at a time and hung on the dead
connection. HTTP/2 liveness pings now drop a dead connection within about 1.5 s, and the client asks every node for
the placement at once.

The placement moved into two 64-group shards while the cluster ran, when 26.11.59 finalized feature level 4.

Known limits:
- **Partitions between two disks:** with two disks, or a link broken in one direction only, no majority can decide
  which disk is cut off, so writes to the affected groups wait until the link heals.
- **Rolling upgrades with VMs running are untested.** VMs with network interfaces live-migrate since Cloud
  Hypervisor v55 (0029), but these tests stopped the VM before each rollout. Live migration of a VM with a
  distributed volume is part of 0037.

## Consequences

- Amafu takes on the responsibility a storage system carries. Data safety rests on the pure core and on fault
  injection in the simulated world. No step that writes to disks ships until steps 10 and 11 pass for it.
- **Writes wait for every current copy:** with three copies, the slowest member sets the write latency. The placement
  controller removes a member that stays slow rather than waiting on it.
- A 3-node cluster with three copies keeps a third of its raw capacity usable. It survives one node down for
  maintenance plus one failure, at a cost that erasure coding lowers as the cluster grows.
- `ublk` costs a pass through the kernel on every I/O. If benchmarks on NVMe show it matters, a vhost-user-blk path
  can be added behind the same attach target.
- The SPDK and Ceph backends stay for operators who already run them.
