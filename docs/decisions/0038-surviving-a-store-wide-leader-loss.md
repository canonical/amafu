# 0038: Surviving a store-wide leader loss without fencing every node

Status: proposed

## Context

At 01:43 on 2026-11-30, during the 26.11.57 rollout, the lab host was starved by a build in the dev container. The
store had no leader for about 9 s. Every node failed to renew its 8 s lease, so every node's watchdog reset it,
and the whole cluster went down at once. VMs on all three nodes were killed. Two nodes recorded recoveries for their
peers before the reset, and the recoveries failed later because the nodes came back.

Fencing keeps one rule: a node that cannot prove it still holds its lease must stop running VMs before anyone else
may start them. A node that cannot reach the store cannot tell these two cases apart:

1. It is cut off from a store that works. Other nodes can see its lease expire and restart its VMs elsewhere. It
   must fence.
2. The store has no leader at all. Nobody can write anything, so nobody can mark the node lost or restart its VMs.
   Fencing protects nothing, and every node does it at the same moment.

Today both cases end with a watchdog reset.

## Decision

A node tells the two cases apart by asking its peers directly, not by asking the store:

- Every node already serves the inspection port (7449) with mutual TLS between core members. It gains
  `GET /v1/store-view`. That endpoint answers with the term and leader the local store replica last saw, and with the
  time it last heard from a leader.
- When a lease renewal fails, the node keeps feeding its watchdog only while a **majority of voters**, itself
  included, answer within 1 s that they have no leader either, at a term no higher than its own. A majority that is
  leaderless cannot elect a leader that excludes this node without some of them answering otherwise. So no peer can
  have marked this node lost in the meantime.
- If any voter reports a leader, or a majority does not answer, the node fences as it does today.
- A recovery can only start after a leader is elected, and after the lost node's lease has been expired for a full
  lease **measured by the new leader from its election**. A node that was still holding off its watchdog therefore
  has at least one lease length to notice the new leader and either renew or fence.
- The hold-off is capped at 60 s. After that the node fences anyway, so a store that never recovers still ends in a
  known state.

## Consequences

- A short store outage pauses control-plane writes but no longer kills VMs.
- A partitioned node behaves exactly as before: it cannot gather a leaderless majority, so it fences.
- The leader must record its election time. The recovery controller must wait from `max(lease expiry,
  leader elected at + lease)` instead of from the lease expiry alone.
- The safety argument depends on voters answering honestly about their own replica. Voters are core members with node
  identity certificates, the same trust the store itself already relies on.
- This needs failure tests: store-wide stalls of 5 s, 15 s and 90 s; a partition of one node during a store-wide
  stall; and a leader elected during the hold-off.
