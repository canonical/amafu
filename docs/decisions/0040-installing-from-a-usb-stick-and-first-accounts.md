# 0040: Installing from a USB stick, joining machines, and the first accounts

Status: proposed

## Context

Amafu installs only from MAAS today (decision 0022). An installer program on the operator's machine writes each
node's disk through an in-memory Ubuntu, acts as the cluster's certificate authority, and leaves the operator a
`cluster-credentials.json` with an admin token. Three things are missing:

- **Installing without MAAS:** a machine booted from a USB stick, set up through a wizard.
- **Adding machines without the installer:** today the installer is the only thing that can issue a node's
  certificate.
- **People:** there are only bearer tokens. There are no user accounts, no sign-in through an organisation's
  identity provider, and the first admin credential is created at install time.

## Decision

### Two ways to install, one result

- **MAAS** (decision 0022) stays as it is, except that it no longer creates admin credentials (see "Accounts" below).
- **USB stick:** `image/build installer` produces `amafu-<version>-installer.img`. It holds:
  - the signed boot loader;
  - the signed node image, verified against the image keys when it is built;
  - a small writable partition for an answer file and logs.

  The stick boots the same kernel and node binary as an installed node. A GRUB entry passes `amafu.mode=install`,
  which starts the wizard instead of the node. It boots through UEFI only, with Secure Boot through the shim the image
  already uses.
- **Shared code:** both paths write the disk with the same code and build the node's configuration with the same code.
  The partitioning in the MAAS installer's `user_data.rs` script is ported to Rust and used by both, so a node is
  identical whichever way it was installed.

### The wizard

The wizard runs on the local console and on the serial console, so it also works through a BMC's serial-over-LAN. Its
steps:

1. **Checks:** the image signature, UEFI, processors and virtualisation, memory, disks, network links and the clock.
   A missing requirement stops the wizard here.
2. **Create a new cluster, or join one:** asked first, because it decides the questions that follow.
3. **Cluster:**
   - creating: the cluster name, and an optional cluster address;
   - joining: the join code, read without the network.
4. **Network:**
   - one interface or a bond of several, an optional VLAN on top of either (see "Network bonding and VLANs"
     below), a static address, gateway and DNS;
   - DHCP is left out: nodes need addresses that never change;
   - the installer suggests the interface on the cluster's network;
   - it checks that the gateway answers, the address is free and DNS answers;
   - when creating, it also checks the cluster address is free;
   - when joining, it contacts the cluster and shows what the invitation allows.
5. **Install disk:**
   - the chosen disk is erased, and other disks are left alone;
   - the operator chooses how the disk is used (see "Disk layout" below).
6. **This machine** (creating only): name, zone and roles. The first machine must be a core member. A joining
   machine takes its roles and zone from the invitation, and the cluster proposes its name.
7. **Summary:**
   - typing the disk's name confirms erasing it;
   - the answers are saved to the stick as `install.yaml`;
   - an answer file found on the stick skips the questions;
   - the answer file uses the same fields as a machine in the MAAS install description.

The installer writes the disk, checks the image file by file against its signed manifest, and sets the firmware to
start from the disk. Nothing is written before the summary is confirmed.

### Disk layout

The install disk gets:

| Partition | Size | Holds |
| --- | --- | --- |
| `amafu-boot` | 256 MiB, FAT32 | the boot loader and image slots A and B |
| `amafu-data` | all of the disk, or the size chosen | the cluster store on core members, image cache, `local-disk` volumes, logs |
| `amafu-storage` | the rest, when the disk is split | space for distributed storage |

The install disk step offers:

```
  Use of nvme0n1 (1 TB)
  (•) All of it for Amafu's own data
  ( ) Split it:  Amafu's data  [200 GiB]   distributed storage  the rest (≈ 800 GiB)
```

- **The minimum size of `amafu-data` is 64 GiB.** The wizard refuses a split that leaves less.
- **Defaults:**
  - a compute-only node with no other disk defaults to splitting;
  - every other machine defaults to "All of it".
- **Core members:** splitting is allowed, with a warning. The cluster store syncs to disk on every change, and
  distributed storage I/O on the same SSD slows the store down. The lab saw this cost leaders and reset nodes.
- **What the node reports:** the inventory reports an `amafu-storage` partition as a block device, named
  `<node>-<disk>-storage`, of the disk's class. A distributed backend claims it like a whole disk.
  - This means the disk service accepts a partition that carries Amafu's partition label. Every other partitioned
    disk stays unavailable, as today.
  - The disk label, the extent store and secure erase already work on any block device.
- **MAAS:** the MAAS install description gains the same optional split, as `data_size` on a machine.

### Network bonding and VLANs

A node's underlay can be a bond of several interfaces instead of one, and it can be a VLAN on top of an interface
or a bond.

#### Bonding

A bond This keeps a node reachable when a cable,
a port or a switch fails, which matters more for Amafu than for most hosts: a node that loses the store for 8 s is
fenced and reset.

- **Where it is set:**
  - the wizard's network step lists every interface with its link and speed; choosing two or more makes a bond;
  - the answer file, and a machine in the MAAS install description, gain the same optional `bond` section;
  - the node configuration's underlay gains it too, so both installers produce the same node.
- **What the operator chooses:**
  - the members, by MAC address, so a renamed interface after a kernel or firmware change cannot break the bond;
  - the mode, `active-backup` by default, since it works with any switch; `802.3ad` (LACP) when the switch ports
    are configured for it; `balance-xor` is also offered;
  - for `802.3ad` and `balance-xor`, the transmit hash policy (`layer3+4` by default) and, for LACP, the rate
    (`fast` by default, so a dead link is noticed within 3 s);
  - link monitoring uses MII every 100 ms; the bond is named `bond0`.
- **Example, in an answer file:**

  ```yaml
  network:
    bond:
      mode: 802.3ad
      members: ["3c:ec:ef:00:00:01", "3c:ec:ef:00:00:02"]
    address: 10.0.0.11/24
    gateway: 10.0.0.1
  ```

- **How the node sets it up:** at boot, before the store starts, through rtnetlink as for a single interface:
  - it loads the `bonding` module (added to the node image's module list);
  - it creates `bond0` with the chosen settings, enslaves the members found by MAC address, gives the bond the
    first member's MAC address, and brings it up;
  - everything that used the underlay interface name (the datapath's nftables rules, the overlay, the cluster
    address announcements, the local services) uses `bond0`; nothing else changes.
- **What the cluster shows:**
  - the Node's status reports the bond's mode and each member's link state and speed;
  - a member that is down makes the node's health a warning, and the dashboard's Nodes page shows which one;
  - a bond with every member down is the same as a dead underlay today.
- **Limits:** the underlay MTU applies to the bond and its members. Changing a node's bond after install means
  editing its configuration and restarting it, as for any underlay change; there is no live change.

#### VLANs

Many sites put servers' management or cluster traffic on a tagged VLAN of a trunk port, often over a bond.

- **Where it is set:** the wizard's network step has an optional "VLAN ID" field, from 1 to 4094, under the
  interface or bond choice; the answer file, the MAAS install description and the node configuration's underlay
  gain an optional `vlan` with the same meaning.
- **Example, a VLAN over a bond:**

  ```yaml
  network:
    bond:
      mode: active-backup
      members: ["3c:ec:ef:00:00:01", "3c:ec:ef:00:00:02"]
    vlan: 120
    address: 10.0.120.11/24
    gateway: 10.0.120.1
  ```

- **How the node sets it up:** after the interface or bond is up, it loads the `8021q` module, creates the VLAN
  interface (`eno1.120` or `bond0.120`) through rtnetlink, and puts the address, the gateway route and the cluster
  address on it. The parent carries no address. Everything that used the underlay interface name uses the VLAN
  interface instead.
- **MTU:** the VLAN interface takes the underlay MTU and the parent gets the same, since the tag fits in the
  Ethernet header's allowance; the overlay's MTU is worked out from it as today.
- **What the cluster shows:** the Node's status reports the VLAN ID with the interface or bond under it.
- **Limits:** one VLAN per node underlay. Workloads' own networks stay on the overlay; putting VMs straight onto
  site VLANs is a separate feature.

### Joining a cluster

A joining machine needs a certificate from the cluster. It gets one by presenting a join code.

- **Where codes come from:**
  - **Every core member's console** shows a join code under the dashboard address. This is the default, with no CLI
    needed.
  - **`amafu node invite`** and the dashboard's "Add machine" make codes with more freedom: a chosen zone, the core
    role, a longer life, or several uses.
- **Console codes are:**
  - valid for 10 minutes, then replaced;
  - good for one machine, then replaced;
  - for a compute node in the zone of the core member showing the code.
- **What a code is:** short, such as `R7QK-M2TX-D9HF`. It doesn't carry the cluster's address or certificate.
  - The joining machine finds the cluster on the underlay network, or the operator types its address.
  - The code then authenticates both sides through a password-authenticated key exchange. The cluster proves it
    knows the code, so the machine can trust the cluster's certificate. The machine proves it too, before it sends its
    certificate request.
  - A wrong code fails without revealing anything. Five failures replace the code.
- **Where codes are kept:** the cluster keeps codes, their limits and their use as `NodeInvitation` objects. Secrets
  are stored hashed, and every use is audit-logged.
- **Who signs:** core members sign the joining machine's certificate. So the cluster's certificate authority lives
  in the cluster, as a secret only core members read.
  - A USB-created cluster makes its authority on the first machine.
  - A MAAS-installed cluster uploads its authority from the installer at the end of installation. Invitations work
    the same on both.
- **Approval on the dashboard,** a later addition: the joining machine shows "Waiting for approval" with its
  fingerprint, and an admin approves it from the Nodes page, choosing roles and zone.

### Accounts

- **No credentials at install time:** installing creates no user and no token.
  - The MAAS installer uses a short-lived install token, which the cluster revokes when installation ends.
  - The USB installer needs none.
- **The first account:**
  - The first person to sign in creates the administrator account: a username and a password.
  - Creating it needs a one-time **setup code** shown on the first core member's console. For MAAS installs, the
    installer's output shows it.
  - The code stops working once the first account exists. Without it, whoever reaches the dashboard first would own
    the cluster.
- **Users:**
  - `User` objects hold the username, source (local or OIDC), whether the account is enabled, and roles: cluster admin,
    or Admin, Operator, Member or Viewer per project, as today.
  - Local passwords are hashed with Argon2id, in objects the API never returns.
- **The admin page** lets an admin:
  - manage users: create, enable and disable, reset passwords, assign roles, delete;
  - configure OIDC: issuer, client ID, client secret (write-only), scopes, the claims for the name and groups, a
    mapping from groups to roles, and a button to test the setup;
  - switch local sign-in on or off.
- **OIDC sign-in:** the authorization code flow with PKCE. A first OIDC sign-in creates the user with the roles its
  groups map to, or with none until an admin grants some.
- **The last local admin** can't be deleted, disabled or demoted.
- **When the identity provider is unreachable:**
  - Core members check it every 15 seconds. After a minute of failures, the sign-in page shows the local form again,
    even when local sign-in is off.
  - That fallback admits local admins only. It is rate-limited and audit-logged, and the dashboard shows a banner while
    it is active.
  - Once the provider answers again for a while, the local form goes away. Sessions already open stay open.
- **CLI and automation:**
  - `amafu login` signs in with a password or the OIDC device flow and keeps a personal token that expires.
  - Service accounts stay for automation.
- **Recovery:** with no admin left who can sign in, a command on a core member's console prints a new setup code.

### Open questions

These are the defaults chosen above, to confirm or change:

1. Should console join codes stop once the first admin account exists, or stay until an admin turns them off?
   Default: they stay until turned off.
2. Should a console code be able to join a core member? Default: no, it joins compute nodes only.
3. Should the OIDC fallback admit local admins only, or every local user? Default: local admins only.
4. What rights does a first OIDC sign-in get: none, those from mapped groups, or no account unless an admin created
   it first? Default: the roles from mapped groups, otherwise none.
5. Should TOTP for local admins come with this work, or later? Default: later.
6. Should splitting the disk be the default for compute-only nodes with no other disk? Default: yes.

## Status and remaining work

### Done (2026-12-01)

Tested on the lab by booting the signed installer image in an LXD VM and driving its serial console:

- **Boot media:** `image/installer` builds the stick (one `amafu-installer` partition holding the boot loader, the
  signed image, its keys and an optional `install.yaml`). Its GRUB menu installs on the local or serial console or
  starts the system already installed.
- **Shared installation code** in `amafu-installation`: the GPT and disk layout (with the optional `amafu-storage`
  partition), the boot partition's contents, the node configuration builder, the answer file, and checking the
  stick's image against its signature. The MAAS installer uses the same configuration builder.
- **The wizard** (`amafu-install-wizard`): every step as one tested state machine drawn on 80 by 24, run by the node
  in install mode. Installing from an answer file skips it.
- **First start:** the first member writes the cluster version, the cluster's authority (`ClusterAuthority`, a node
  secret) and the cluster address, then removes them from its configuration file.
- **Storage partitions:** the disk service offers `amafu-storage` as its own block device, `<node>-<disk>-storage`.
- **Accounts, local part:** `User`, `UserPassword` (Argon2id), `AccountSettings`, `OidcClientSecret` and
  `AccountSetup`; `/v1/sign-in`, `/v1/setup` and `/v1/users/{name}/password`, rate-limited and audited; the last
  local admin is protected; the setup code shows on the first core member's console; the identity provider is
  watched every 15 s; the dashboard signs in with a password or the setup code and has an Accounts page.

Deviation: the MAAS installer still writes disks with its shell script in the in-memory Ubuntu, which has no Amafu
binaries. Only the layout and the node configuration are shared with the stick.

### Remaining, in order

Each step ends with its tests and, where it touches a node, a lab run with serial screenshots.

1. **Finish the installer:**
   - the wizard's network checks: the gateway answers, the address is free, DNS answers, and the cluster address is
     free when creating;
   - a UEFI boot entry for the installed disk, written through efivarfs, with the stick's "start installed system"
     entry kept as the fallback;
   - the warning on core members that split their disk;
   - the test harness reattaches to the console after a reboot (LXD restarts the VM's process) and renders GRUB
     at the firmware's terminal height;
   - lab runs: from an answer file, a wrong image signature, and the stick pulled out while the disk is written.
2. **Network bonding and VLANs** as described above: the configuration, the node's set-up at boot, the wizard's
   choice of interfaces and VLAN ID, the answer file and MAAS description, and the Node status and health. Lab:
   - a VM with two NICs in `active-backup`; remove one NIC while a VM workload pings and the store keeps its
     leader; `802.3ad` is checked for its configuration only, since the lab's Linux bridge does not speak LACP;
   - a VM on VLAN 120 over that bond, with the lab host's `maasbr0.120` as its gateway, installed from the stick
     and reachable at its cluster address on the VLAN.
3. **Finish accounts:**
   - OIDC sign-in with the authorization code flow and PKCE, through the dashboard; a first sign-in creates the
     user with its mapped role or none; the Accounts page's "Test" button checks the provider's discovery
     document and the client credentials;
   - the fallback banner inside the dashboard while local admins are let in;
   - `amafu login` with a password or the OIDC device flow, keeping an expiring personal token;
   - recovery: the console's status screen gives a new setup code when no admin can sign in;
   - MAAS: a short-lived install token the cluster revokes at the end, the setup code in the installer's output,
     and the installer uploads its authority as `ClusterAuthority`;
   - lab: setup, sign-in and the Accounts page in a browser; an identity provider that goes away and comes back.
4. **Joining:**
   - check in the lab that quorium promotes new voters on its own up to three; its source says it does. If it does,
     core members can join with a code made by `amafu node invite --role core`; if not, core joins are refused
     with that reason and an upstream request is written;
   - `NodeInvitation` objects, the code exchange (SPAKE2 over the API port), discovery on the underlay, and core
     members signing the joining node's certificate with the cluster's authority;
   - console codes on every core member's status screen, replaced after 10 minutes, one use or five failures;
   - the wizard's join path and the answer file's `join`;
   - `amafu node invite` and the dashboard's "Add machine";
   - lab: a cluster of three from one stick, joining a MAAS-installed cluster, and wrong, expired and reused codes.
5. **Distributed storage on split disks:** a backend claims the `amafu-storage` partitions of three nodes; the
   storage failure tests run against them.
6. **Docs:** the USB install guide, the accounts guide, bonding and VLANs in the network reference, and the decision
   marked accepted.

## Consequences

- An operator can stand up a cluster from one stick, with nothing else but a browser. Every node ends up the same
  whichever way it was installed.
- The cluster's certificate authority moves into the cluster. A compromised core member could then issue node
  certificates. Today, a compromised installer machine could.
- A single SSD can serve both Amafu and distributed storage. On core members that trades store latency for capacity,
  which the wizard says plainly.
- Admin tokens in files go away. People sign in as themselves, and every action in the audit log names a person.
