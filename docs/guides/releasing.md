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

The files stay in `dist/<version>/` with their `SHA256SUMS`.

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
| `--allow-dirty` | release uncommitted changes |
| `--key`, `--base-url` | another key, or another website address |

`JOBS` sets how many compiler jobs the build uses (2 by default).
