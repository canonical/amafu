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
   - the interface, DHCP or a static address, gateway, DNS and an optional VLAN;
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

## Order of work

1. **Boot media and an unattended install:**
   - the installer image;
   - the shared disk writer, with the optional `amafu-storage` partition;
   - a first node that starts a cluster with one core member from an answer file.
2. **Partitions for distributed storage:**
   - the inventory reports `amafu-storage` partitions;
   - the disk service claims them;
   - lab tests with a split disk under failure.
3. **Accounts:**
   - users and passwords, the setup code, the first-account page, the admin page;
   - OIDC sign-in and the fallback;
   - `amafu login`;
   - removing install-time admin tokens from the MAAS installer.
4. **Joining:**
   - the authority inside the cluster;
   - invitations, the code exchange and signing;
   - console codes;
   - growing the store from one core member to three after install.
5. **The wizard:**
   - one tested state machine for its screens;
   - the console and serial rendering.
6. **The dashboard:**
   - "Add machine";
   - pending machines for approval;
   - the install guide.
7. **Lab tests:** LXD VMs booting the installer image as a USB disk, covering:
   - a cluster of three from scratch;
   - joining a MAAS-installed cluster;
   - a wrong or reused code;
   - the stick pulled out while the disk is written;
   - the identity provider becoming unreachable.

## Consequences

- An operator can stand up a cluster from one stick, with nothing else but a browser. Every node ends up the same
  whichever way it was installed.
- The cluster's certificate authority moves into the cluster. A compromised core member could then issue node
  certificates. Today, a compromised installer machine could.
- A single SSD can serve both Amafu and distributed storage. On core members that trades store latency for capacity,
  which the wizard says plainly.
- Admin tokens in files go away. People sign in as themselves, and every action in the audit log names a person.
