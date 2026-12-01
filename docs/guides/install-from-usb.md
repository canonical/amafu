# Installing from a USB stick

A cluster can start from one machine booted from a USB stick, with nothing else but a browser. Every node ends up the
same as one installed from MAAS (decision 0040).

## Make the stick

```sh
image/build release
image/installer --image-directory image/output/release --manifest node-image.json \
    --image-keys image-keys --output amafu-installer.img [--answers install.yaml]
sudo dd if=amafu-installer.img of=/dev/sdX bs=4M conv=fsync
```

- `node-image.json` is the image's signed manifest, from `amafu release sign`. `image-keys` lists the trusted
  public keys, one hexadecimal key per line. The installer checks the image against them before it writes anything.
- With `--answers`, the stick installs without asking anything (see "Answer files" below).

The stick boots through UEFI, with Secure Boot through the same shim as the installed system. Its menu offers:

| Entry | Use |
| --- | --- |
| Install Amafu | the wizard on the screen and keyboard |
| Install Amafu on the serial console | the wizard on ttyS0 at 115200, for a BMC's serial-over-LAN |
| Start the Amafu already installed | chosen by itself when the machine's disk has Amafu |

## The wizard

Seven steps, and nothing is written before the last:

1. **Checks:** the image's signature, UEFI and Secure Boot, hardware virtualisation, at least 4 GiB of memory, a
   disk, a network interface and the clock.
2. **Create a new cluster, or join one.**
3. **Cluster:** a name and an optional cluster address for a new cluster, or a join code (see "Adding machines").
4. **Network:** pick one interface, or two or more to bond them, an optional VLAN ID, a static address, the
   gateway and DNS servers. The wizard then checks that the address and the cluster address are free, and that the
   gateway and DNS answer. A taken address stops it; an unanswered gateway or DNS server asks you to press Enter
   again.
5. **Install disk:** all of it for Amafu, or split: Amafu's data (at least 64 GiB) and the rest as an
   `amafu-storage` partition for distributed storage. Splitting a core member's disk slows the cluster store, and the
   wizard says so.
6. **This machine** (new clusters only): name, zone, and whether it also runs workloads.
7. **Summary:** type the disk's name to erase it. The answers are saved on the stick as `install.yaml`.

The installer writes the boot partition, checks every file against what it wrote, puts the disk first in the
firmware's boot order, and restarts. If anything fails, the reason is shown and also saved on the stick as
`logs/install-failure.txt`.

## The first start

The first machine creates the cluster: its version, its certificate authority and its cluster address. Its console
then shows a one-time setup code:

```
  No administrator account exists yet.
  Open https://10.0.0.50/ and create it with the setup code  K4BD-BYH7-5MCW
```

Open the dashboard, type the code, and choose the administrator's username and password. The accounts guide
covers the rest.

The console also shows the SHA-256 fingerprint of the cluster's certificate authority. To use the command line,
fetch the certificate and check it against that fingerprint:

```sh
curl -k https://10.0.0.50:7443/v1/certificate-authority > prod-east-ca.pem
openssl x509 -in prod-east-ca.pem -noout -fingerprint -sha256
export AMAFU_ENDPOINT=https://10.0.0.50:7443 AMAFU_CERTIFICATE_AUTHORITY=prod-east-ca.pem
amafu login
```

## Adding machines

A new machine joins with a join code, typed into the wizard's third step:

- **From a core member's console:** each core member shows a code that joins one compute machine in its zone. It
  lasts 10 minutes, and a new one appears after it is used or expires.
- **From the dashboard:** Nodes, then "Add machine", for a code that joins several machines or lasts longer.
- **From the command line:** `amafu node invite [--zone rack-b] [--uses 5] [--hours 48]`.

The machine finds the cluster on its network, or uses the cluster address typed beside the code. The code proves
both sides to each other through a password exchange: the cluster never receives the code, and a wrong code reveals
nothing. Five tries with wrong codes retire it. The cluster then signs the machine's certificate and sends its
whole configuration, encrypted with the exchanged key. The wizard shows the cluster's name, the roles and zone the
code grants, and the name the cluster proposes.

Codes join compute machines only. A cluster made from a stick keeps the one core member it started with; growing
the store needs more work (see the decision).

## Answer files

An answer file skips the questions. It holds the same answers as the wizard:

```yaml
version: 1
cluster:
  create:
    name: prod-east
    address: 10.0.0.50/24
network:
  bond:
    mode: 802.3ad
    members: ["3c:ec:ef:00:00:01", "3c:ec:ef:00:00:02"]
  vlan: 120
  address: 10.0.120.11/24
  gateway: 10.0.120.1
  resolvers: [10.0.120.2]
disk:
  device: nvme0n1
  data_gibibytes: 200
node:
  name: node-1
  zone: rack-a
```

- `cluster` is `create` with a `name` and optional `address`, or `join` with a `code` and optional `address`.
- `network` takes an `interface` or a `bond`, not both (see the network reference).
- Leave `data_gibibytes` out to give the whole disk to Amafu.
- `roles` under `node` defaults to `[core, compute]`; a new cluster's first machine must be a core member.
