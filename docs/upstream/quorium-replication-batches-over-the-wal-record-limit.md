# Bug and feature request: a replication batch larger than 64 MiB wedges the whole cluster for good

Against quorium `0.1.0-alpha.2` (openraft `0.10.0-alpha.37`), TCP transport, QUIC disabled.

## Summary

A follower writes each batch of entries it receives from the leader as a single WAL record. The WAL refuses any record larger than 64 MiB, and the leader sizes batches by entry count, never by bytes. Suppose a follower falls a few hundred entries behind while those entries are large, because the application rewrites a large value often. Then every batch the leader builds for that follower is over the limit, and the follower refuses each one.

The leader retries forever with the same batch, and retrying never makes it smaller. With two of three voters behind, there is no quorum. Restarting nodes doesn't help, because the oversized entries are already in the leader's log. Nothing in quorium's API lets an application recover from this.

We ask for:

1. A follower stores a batch of any size (bug).
2. The leader caps a batch by bytes as well as by entry count.
3. A refused append is logged and counted, and is visible in the API.

## What we observed

In Amafu's lab, a three-voter cluster, on 2026-11-25:

- A bug in Amafu rewrote one value a few times a second for about four minutes. With 300 entries per batch, the refused batches work out to about 280 KB per entry.
- From then on, all three nodes logged the same refusals for every append the leader sent:
  `unexpected response Failed("when Write Logs: core::io::error::Error: wal record of 84320219 bytes exceeds the limit")`.
  Records of 84 to 131 MB were refused, `when:(stream-replication)`.
- No leader could commit anything. The application's leases lapsed, and every node's watchdog reset it every few minutes. After each restart the same batch was rebuilt and refused again.
- The cluster never recovered. We rebuilt the lab with an empty store.

## Reproduction

We have not yet run these steps outside the lab. They follow from the cause below. Three voters, `default-features = false`:

1. Stop one voter.
2. Overwrite one key 400 times with a 300 KB value each time.
3. Start the voter again. The leader's first append to it carries up to 300 entries, about 90 MB, and the follower answers `wal record of … bytes exceeds the limit` on every retry.
4. Stop a second voter and start it again. It meets the same refusal, so there is no quorum, and the cluster stays down.

## Cause

- `quorium-store/src/wal_log.rs`: `WalLog::append` collects every entry it is given into one `Record::Entries { shard, entries }` and writes it with a single `inner.write`.
- `quorium-store/src/wal.rs`: `MAX_RECORD` is 64 MiB, and `frame` returns `WalError::TooLarge` for a larger payload.
- openraft's `Config::max_payload_entries` defaults to 300 entries, and nothing caps a batch by bytes. quorium neither overrides it nor lets the application set it (`quorium/src/node.rs` only adjusts `max_in_snapshot_log_to_keep`).
- The transport carried these batches without complaint, so the WAL is the only limit they hit, and they hit it after the network cost was already paid.

## Requested changes

### 1. Store a batch of any size

`WalLog::append` should split its entries across as many records as needed, each within `MAX_RECORD`. It should flush them as one durable unit, under one flush callback. An entry that is larger than `MAX_RECORD` on its own should be refused when the leader proposes it, with an error the client can see, never when a follower replicates it.

### 2. Cap a batch by bytes

Have the leader stop adding entries to an append once a byte budget is reached, for example 8 MiB by default, configurable with something like `Builder::max_append_bytes`. Always send at least one entry. Expose `max_payload_entries` too, so an application with large values can lower it.

### 3. Make refused appends visible

- Log a refused append at warn level on both sides, with the follower, the batch size in entries and bytes, and the error.
- Count refusals per follower in `Stats`.
- Report a follower whose appends keep failing in the per-follower progress asked for in [quorium-snapshot-transfer-and-follower-lag.md](quorium-snapshot-transfer-and-follower-lag.md).

### 4. A way out for an already wedged cluster

Once (1) or (2) ships, a wedged cluster recovers on its own after an upgrade. Until then, an application has no way out short of wiping the store. Either of these would help: an operator command that makes the leader send a snapshot instead of log entries, or a `max_append_bytes` setting that can be lowered on the leader without restarting it.

## How Amafu works around it today

- The loop that caused this is fixed. Disks keep their heartbeat going while they recover groups, and a primary only promotes copies the placement calls reachable.
- Amafu still writes its whole storage placement (128 groups) on every membership change. Promotions should be batched into one write per pass, so a recovery after a node restart doesn't write the placement once per group.
- None of this removes the risk. Any application bug or legitimate burst that rewrites a large value while a follower is behind can wedge the cluster again.
