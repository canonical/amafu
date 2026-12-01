# Installing a cluster

Amafu installs from MAAS, or from a USB stick (see "Installing from a USB stick"). With MAAS, the installer runs on
a machine that reaches both MAAS and the nodes' addresses, writes each machine's disk through an in-memory Ubuntu,
and becomes the cluster's first certificate authority (decision 0022), which it hands to the cluster at the end.

## Get the command

```sh
sudo snap install amafu
```

The snap is strictly confined: keep install descriptions, keys and the state directory under your home directory,
outside hidden folders (decision 0027). Until it is in the Snap Store, install a built one with
`sudo snap install --dangerous amafu_<version>_amd64.snap`.

## Before you start

- MAAS, with the machines commissioned and `Ready`, and an API key for a user who may deploy them.
- At least one machine with the `core` role; three core members, one per zone, survive the loss of any one.
- A signed node image: the bundle the image build produced, its manifest from `amafu release sign`, and the public
  half of the key that signed it. Put the bundle and the boot loader bundle where the machines can download them.
- Local NVMe on core members. Quorium writes on every change; on network storage the cluster is bound by the disk
  (decision 0024).

```sh
amafu release create-key --private-key release.key          # prints the public key
amafu release sign --private-key release.key --bundle node-image.tar \
    --version 26.04.1 --feature-level 1 --url https://images.example/node-image.tar > manifest.json
```

## The install description

```yaml
version: 1
cluster:
  name: prod-east
  image: { ... }                # the manifest amafu release sign printed
  boot_loader:
    url: https://images.example/boot-loader.tar
    digest: sha256:...
  image_keys: ["<public key>"]
  resolvers: [10.0.0.2]
  address: 10.0.0.50/24         # the cluster address: the dashboard and the API answer on it
maas:
  url: http://maas.example:5240/MAAS
  api_key: consumer:token:secret
machines:
  - hostname: node-1             # the machine's name in MAAS
    node: node-1                 # its name in Amafu
    roles: [core, compute]
    zone: zone-a
    underlay:
      interface: eno1
      address: 10.0.0.11/24
      gateway: 10.0.0.1
  - hostname: node-4
    node: node-4
    roles: [compute]
    zone: zone-a
    underlay: { interface: eno1, address: 10.0.0.14/24, gateway: 10.0.0.1 }
```

A machine may also have a `management` address that the installer reaches it on, when the underlay is not routed to
the installer.

The cluster `address` is optional. It is a free address on the nodes' network, with that network's prefix length.
One core member holds it at a time; when that member stops, another takes it over within a few seconds.

## Install

```sh
amafu install --description cluster.yaml --state-directory ~/amafu-prod-east
```

The installer deploys core members first, then the other nodes, waits until each runs the image and confirms it,
and records the image as the cluster's. It keeps a journal in the state directory: if it stops, run the same command
again and it continues from the last finished step.

The state directory holds `cluster-credentials.json`, with the cluster's certificate authority and an install
token that expires 6 hours after the install started. Keep it safe and readable only by you. At the end, the
installer prints a setup code: create the first administrator with it on the dashboard (see "Accounts and signing
in").

## Connect

```sh
jq -r .authority.certificate_pem ~/amafu-prod-east/cluster-credentials.json > prod-east-ca.pem
export AMAFU_ENDPOINT=https://10.0.0.50:7443,https://10.0.0.11:7443,https://10.0.0.12:7443,https://10.0.0.13:7443
export AMAFU_CERTIFICATE_AUTHORITY=prod-east-ca.pem
amafu login
amafu node list
amafu upgrade status
```

Name the cluster address and every core member in `AMAFU_ENDPOINT`: reads, and `--wait` while an upgrade restarts
members, move to the next one that answers.

## The dashboard

Core members serve the dashboard (decision 0035) on port 443 of the cluster address, and of their own addresses.
It is part of the node image, so every upgrade upgrades it too. People sign in with their own account, or with a
token; the dashboard can do only what they may.

To give a cluster an address after installing it, or to change it:

```sh
amafu cluster-address set 10.0.0.50/24 --state-directory ~/amafu-prod-east
```

The installer's authority issues the address's certificate. To present a certificate browsers already trust, pass
`--certificate` and `--private-key` instead of `--state-directory`.

Core members serve the dashboard by default. To stop one from serving it, or to let it serve again:

```sh
amafu node update node-3 --remove-role dashboard
amafu node update node-3 --add-role dashboard
```

The cluster address needs feature level 2: on a cluster installed with an older image, finalize an upgrade to a
release that supports it first.

## Storage and audit export

```sh
amafu storage-backend create local --local-disk
amafu storage-backend create archive --nfs 10.0.3.10:/srv/amafu
amafu storage-backend create flash --provider-file flash.yaml      # NVMe/TCP, Ceph RBD or a plugin
amafu audit-sink create siem --file syslog.yaml
```

See [storage plugins](storage-plugins.md) for backends provided by a vendor's plugin.

### Distributed storage

Amafu can keep volumes on disks in the compute nodes themselves, in several copies on different nodes or zones, with
nothing else to install. Every compute node reports the disks it has; disks with partitions, filesystems or other
data on them are listed with the reason they cannot be used.

```sh
amafu block-device list
amafu storage-backend create pool --distributed \
    --device node-1-scsi-qemu-harddisk-data --device node-2-scsi-qemu-harddisk-data --device node-3-scsi-qemu-harddisk-data
amafu storage-backend list
```

Amafu takes the chosen disks over and keeps three copies of every volume by default (`--durability copies=2` to
`copies=5`); it needs disks in at least as many failure domains as copies. A node that stops for a reboot is caught up
when it returns; one that stays away for more than ten minutes has its copies rebuilt elsewhere when another failure
domain has room. Give nodes a `storage` network in the install description to keep this traffic off the underlay.
