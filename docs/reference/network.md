# Node network

A node's network section, in its configuration, in an answer file or in a MAAS install description, describes its
underlay: the interface the cluster's traffic uses.

| Field | Meaning |
| --- | --- |
| `interface` or `mac` | one interface, by name or by hardware address |
| `bond` | several interfaces bonded together, instead of `interface` |
| `vlan` | an optional VLAN ID from 1 to 4094, on top of the interface or the bond |
| `address` | the static address, such as `10.0.0.11/24` |
| `gateway` | the default gateway |
| `mtu` | the MTU of the interface, or of the bond and its members |

DHCP is not offered: nodes need addresses that never change.

## Bonds

```yaml
bond:
  mode: active-backup
  members: ["3c:ec:ef:00:00:01", "3c:ec:ef:00:00:02"]
```

| Field | Values | Default |
| --- | --- | --- |
| `mode` | `active-backup`, `802.3ad` (LACP), `balance-xor` | `active-backup` |
| `members` | hardware addresses of the interfaces | |
| `hash_policy` | `layer2`, `layer2+3`, `layer3+4`, for `802.3ad` and `balance-xor` | `layer3+4` |
| `lacp_rate` | `fast` or `slow`, for `802.3ad` | `fast` |

- `active-backup` works with any switch. `802.3ad` needs the switch ports configured for LACP.
- Members are found by their permanent hardware address, so renamed interfaces cannot break the bond.
- The bond is `bond0`, monitored every 100 ms, and takes the first member's hardware address.

## VLANs

With `vlan: 120`, the node creates `eno1.120` or `bond0.120` and puts the address, the gateway route and the cluster
address on it. The interface under it carries no address. One VLAN per node underlay.

## What the cluster shows

For a bond or a VLAN, the Node's status reports the interface, the VLAN ID, the bond's mode and each member's link
and speed. A member without a link makes the node show as degraded on the dashboard's Nodes page.
