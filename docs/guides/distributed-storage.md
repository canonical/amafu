# Running distributed storage

A distributed backend keeps volumes on disks that Amafu takes over in the compute nodes. It keeps one copy, or one
piece, of each 4 MiB extent per failure domain: a zone, or a node when nodes have no zones. Decisions 0036, 0037 and
0039 explain how it works. This guide covers running it.

## Creating a backend

```sh
amafu block-device list                       # disks the nodes found, their class, health and state
amafu storage-backend create pool --distributed \
    --device node-1-nvme-a --device node-2-nvme-a --device node-3-nvme-a \
    [--durability copies=3] [--device-class nvme]
```

- **Failure domains:** `copies=N` needs disks in N failure domains.
- **Device classes:** with `--device-class`, the backend takes only `nvme`, `ssd` or `hdd` disks. A disk named
  `nvme-*` is NVMe, a spinning disk is HDD, and anything else is SSD.
- **Unavailable disks:** a disk with partitions, or with another system's label, shows as `unavailable` and is never
  touched.

## Watching it

```sh
amafu storage-backend list     # copies, capacity, healthy placement groups
amafu block-device list        # per disk: CLASS, HEALTH (SMART) and STATE
```

**Placement group states:**

| State | Meaning |
| --- | --- |
| Healthy | every copy is active |
| Recovering | a copy is being rebuilt on another disk |
| Degraded | a copy is missing and nothing is rebuilding it yet |
| Unavailable | no active copy can be reached; I/O to its extents waits |

**Warnings:**
- *too few failure domains left to rebuild missing copies*: the backend cannot heal until a node or disk returns or is
  added.
- *failing* in the health column: the disk's SMART check failed. Its copies move to other disks if another failure
  domain can take them.

## Adding a disk

Attach the disk to the node, wait until it shows as `available`, then:

```sh
amafu storage-backend add-device pool <block-device>
```

Placement groups rebalance onto it at once, within the recovery budget of 128 MiB/s per disk. The budget drops to a
quarter while guests are busy. Writes keep going throughout.

## Taking a disk out

```sh
amafu storage-backend remove-device pool <block-device>
```

1. The disk's copies are rebuilt elsewhere first.
2. Then the disk is released: its label is erased, and it shows as `available` again.
3. Amafu refuses the removal if it would leave fewer failure domains than the durability needs.

## Replacing a failed disk

A disk that stops answering is reported by its peers within about 3 seconds, and its copies are demoted.

- **For a few minutes:** writes go on with the remaining copies; nothing needs doing if the disk returns.
- **After 10 minutes away:** its copies are rebuilt on other disks.

To replace it for good:

```sh
amafu storage-backend remove-device pool <failed-device>
amafu storage-backend add-device pool <new-device>
```

## Erasing a disk before it leaves the building

```sh
amafu block-device erase <block-device>      # only disks that no backend uses
amafu block-device show <block-device>       # status.erased_at once done
```

The node discards every block, so that each one reads back as zeros. Disks without discard support are written with
zeros instead, which can take hours on a large hard disk.

## Volumes

```sh
amafu volume create data --size 100 --backend pool [--encrypted]
amafu volume create root --size 20 --backend pool --from-image noble     # a root disk; qcow2 or raw images
amafu volume grow data --size 200              # also while a VM uses it; volumes never shrink
amafu volume limit data --iops 2000 --bandwidth 104857600 [--burst 10]
amafu volume limit data --clear
```

- **Growing:** the guest sees the larger disk at once. Grow the filesystem inside it, for example with `growpart` and
  `resize2fs`.
- **Limits:** they apply within a second, also while a VM uses the volume. A burst lets a quiet volume go faster for
  that many seconds' worth of operations.
- **Freeing space:** run `fstrim` in the guest, or mount with `discard`, to free whole 4 MiB extents.
- **Encryption:**
  - Each encrypted volume has its own key, wrapped by the cluster's volume keyring. Disks only ever hold ciphertext.
  - Nobody can read the keyring back through the API.
  - The keyring lives in the cluster store, so **back up the store**: losing it loses every encrypted volume.

## Snapshots and clones

```sh
amafu volume-snapshot create nightly --volume data          # also while a VM writes to it
amafu volume-snapshot list
amafu volume create data-copy --size 100 --backend pool --from-snapshot nightly
amafu volume-snapshot delete nightly                       # once no clone uses it
```

- **Consistency:** a snapshot is crash-consistent. The volume device holds new writes for a moment while those
  already in flight finish, and the snapshot shows as `ready` once the device has moved on.
- **Cost:** a snapshot is instant. The first write to each 4 MiB extent after a snapshot first keeps a copy of the
  old contents, which counts towards the backend's used space until no snapshot needs it. Each disk tidies those
  copies every 10 minutes.
- **Clones:** a clone shares the snapshot's data until it is written. It lives on the same backend as its source
  and is at least as large. A clone of an encrypted volume shares the source's key, rewrapped for the clone.
- **Deleting:** a volume cannot be deleted while it has snapshots, nor a snapshot while it has clones.

## When something goes wrong

| Symptom | Likely cause | What to do |
| --- | --- | --- |
| Guest writes pause for a few seconds | a disk or node stopped answering | nothing; the pause ends when its copies are demoted |
| Groups stay `degraded` | too few failure domains | bring the node back, or add a disk in another failure domain |
| A disk shows `failing` | SMART says it is wearing out | replace it as above |
| A disk is treated as unreachable, but it answers | it is much slower than the other disks (over 200 ms and five times their median) | check the disk and its controller; it rejoins once it is fast again |
| Every node restarts at once | the cluster store had no leader for longer than a lease, so every node fenced itself | find what starved the core members (I/O, CPU or network); see decision 0038 |
