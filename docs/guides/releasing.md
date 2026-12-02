# Releasing

`scripts/release.sh` builds a release from the current commit and publishes it on the website.

```sh
scripts/release.sh --host ubuntu@amafu.org
```

It:

1. builds the node image and the `amafu` command;
2. picks the next version, `YY.MM.N`, from the releases the website already has;
3. signs the image's manifest with the release key, pointing nodes at `https://amafu.org/artifacts/<version>/node-image.tar`;
4. builds the USB installer, which trusts only that key;
5. uploads `node-image.tar`, `node-image.json` and `amafu-installer.img` to the website machine, and checks that the
   website lists the release and serves its installer.

The files stay in `dist/<version>/` with their `SHA256SUMS`. A stable release then tags its commit `v<version>`;
push the tag with `git push origin v<version>`.

## The snap

The `amafu` command reaches operators as a snap. Add `--snap-channel` to build it from the release commit and publish
it in the same run:

```sh
scripts/release.sh --host ubuntu@amafu.org --snap-channel latest/stable
```

The snap takes the release's version and the stable grade from the `v<version>` tag. Without a tag, for example on
the edge track, it is named `<cargo version>+git<commit>` with the devel grade, which the Snap Store accepts only on
the edge and beta channels. `--snap` alone builds the snap into `dist/<version>/` without uploading it.

Snapcraft builds in an LXD instance. Inside a container where LXD cannot nest, build on the machine itself with
`SNAPCRAFT_BUILD_ENVIRONMENT=host`, which needs `sudo`.

Before the first upload, log in and register the name once:

```sh
sudo snap install snapcraft --classic
snapcraft login
snapcraft register amafu
```

On a machine without a browser, export a login made elsewhere:
`snapcraft export-login --snaps amafu --channels latest/stable,latest/edge credentials` and set
`SNAPCRAFT_STORE_CREDENTIALS="$(cat credentials)"`.

## Before the first release

Make the release key once, keep it safe, and back it up:

```sh
amafu release create-key --private-key ~/.config/amafu/release.key
```

Clusters accept only images signed by keys in their `image_keys`. The script prints the public key at the end; put it
in the install description of clusters that should upgrade from the website.

The website machine needs the `amafu-website` service (`scripts/install-website-service.sh`) and SSH access with
`sudo` for `--website`. The script reads the releases and docs folders from the service.

## Options

| Option | Use |
| --- | --- |
| `--website` | also deploy the website from this commit and sync `docs/` |
| `--track edge` | publish a test build named after the commit, listed under edge |
| `--version 26.12.3` | choose the version instead of the next one |
| `--no-upload` | build and sign into `dist/` without publishing |
| `--allow-dirty` | release uncommitted changes (not with `--snap`) |
| `--snap` | also build the `amafu` snap |
| `--snap-channel latest/stable` | also upload the snap and release it on that channel |
| `--key`, `--base-url` | another key, or another website address |

`JOBS` sets how many compiler jobs the build uses (2 by default).
