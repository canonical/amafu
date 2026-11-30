# 0039: Snapshots and clones of distributed volumes

Status: accepted, implemented in 26.11.64

## Context

0037 phase 3 asks for crash-consistent snapshots, clones from snapshots, and root disks made from images on a
distributed backend. Today, a distributed volume is a set of 4 MiB extents named `(volume, index)`. Each extent lives
in the placement group that the name hashes to. Every copy keeps one version of each extent and replicates writes in
version order.

## Decision

### Generations

- Every volume has a **generation**, which starts at 0.
- Taking a snapshot ends the current generation: snapshot *k* holds the volume as it was when generation *k − 1*
  ended, and writes after it belong to generation *k*.
- Every extent copy records the generation of its last write, called its **label**.

### Preserving data before it is overwritten

- A write in generation *G* to an extent labelled *L* < *G* first **freezes** the current contents: the extent store
  keeps them as a frozen copy labelled *L*, then applies the write to the live extent, which is labelled *G* from then
  on.
- The primary freezes before writing, and the freeze replicates to every copy in the same request. It happens in the
  same placement group, under the same extent lock, and with the same replication rules as a write. No placement
  group ever needs to reach another one.
- Discarding an extent labelled *L* < *G* freezes it and leaves a **tombstone** labelled *G* instead of deleting it.
  An extent is deleted outright only when no snapshot can still need it.

### Reading a snapshot

To read snapshot *k*, a client takes, for each extent, the copy with the largest label that is below *k*. It may be the
live extent, a frozen copy, or a tombstone, which reads as zeros. If there is none, the extent was never written
before the snapshot and reads as zeros.

### Taking a snapshot of a volume in use

The volume device is the only writer, so it is the barrier:
1. The node writes the new generation into the device's control file, next to the limits file of QoS.
2. The device holds new requests and waits for those already in flight.
3. It then stamps every later write with the new generation and records the generation in its state.
4. The snapshot becomes `ready` once the device has recorded it.

A volume that no VM uses needs no barrier.

### Clones

- A clone is a new volume with its own extents, plus a **base**: the source volume and the snapshot generation.
- A clone extent that was never written reads from the base, as of that snapshot.
- The first write to such an extent copies the whole base extent into the clone, then applies the write. The client
  does this; it holds the clone's extent lock through its primary for the whole copy.
- Clones may be made from clones, so a base chain is followed until an extent is found.
- **Volumes from images:** an image is imported once per backend into a hidden base volume and snapshotted. Root disks
  are clones of that snapshot.

### Removing snapshots

- When a snapshot is deleted, frozen copies that no remaining snapshot or clone can read become garbage.
- Each disk's scrub pass deletes them, using the snapshot generations it reads from the store.
- A volume with clones cannot be deleted until its clones are.

### Format

- The extent header gains a label and a frozen flag, which raises the disk format to 2.
- Inventories and recovery compare `(address, label, frozen)` instead of addresses alone, so a recovering copy also
  receives every frozen copy.
- Disks on format 1 are upgraded in place when they are opened: every existing extent is live, with label 0.

## Implementation notes

- The disk format did not need to change. The label and the frozen flag sit in a separately checksummed section
  after the existing header checksum, and an all-zero section reads as a live extent labelled 0. Feature level 5
  gates snapshots, so a disk holds frozen copies only once every node can read them.
- A snapshot is recorded with its generation before its volume's generation advances. Otherwise a write in the new
  generation could freeze data before any snapshot names that generation, and a disk's cleanup could forget it.
- A disk's cleanup reads its extent states before it lists snapshots, for the same reason.
- A clone discards by writing zeros, because deleting its extent would expose the base's data again.
- Verified on the lab on 2026-11-30: a snapshot taken while the guest wrote, then a clone attached to a new VM,
  read back exactly the data at snapshot time. A partial write to the clone kept the rest of the inherited extent.

## Consequences

- A snapshot is instant. Each extent costs one extra 4 MiB copy the first time it is written after a snapshot.
- Space used by snapshots shows in the backend's capacity; the dashboard and the CLI show it per volume.
- Backups (0037 phase 3, item 5) export a snapshot's extents and the labels between two snapshots, which gives
  incremental backups.
- The data path gains a third read case (reading through a base) and a freeze step on writes; both need failure tests:
  a primary dying during a freeze, a node dying during a snapshot barrier, and a clone's first write racing a recovery.
