# Accounts and signing in

People sign in as themselves, with a local password or through an OpenID Connect provider. Installing creates no
account and no lasting token (decision 0040).

## The first administrator

The first core member's console shows a one-time setup code until an account exists. `amafu install` prints one
too for MAAS installs. On the dashboard, type the code and choose a username and a password of at least 12
characters; that account is a local administrator. The code then stops working.

## Users

The dashboard's Accounts page lists users and lets an administrator add local users, change their role and
project, turn them off, set new passwords and delete them. Roles are the ones service accounts use: admin, operator,
member or viewer, in one project.

- Passwords are kept as Argon2id hashes that the API never returns.
- The last enabled local administrator cannot be deleted, turned off or demoted, so the cluster stays reachable when
  the identity provider is not.
- Five wrong passwords for one account lock it for a minute. Every sign-in, refused or not, is in the audit log.

## Signing in through an identity provider

On the Accounts page, under Sign-in, choose "Change" and fill in the provider:

| Field | Meaning |
| --- | --- |
| Issuer | the provider's URL; its discovery document is at `/.well-known/openid-configuration` |
| Client ID and secret | the client registered for Amafu; the secret is write-only |
| Scopes | `openid` and whatever gives the name and groups claims |
| Name and groups claims | where the username and the groups are read from |
| Certificate authority | only when the provider's certificate comes from a private authority |
| Group roles | one `group=role@project` per line |

Register `https://<cluster address>/session/oidc/callback` as the client's redirect address. "Check provider" reads
the discovery document and signing keys as a sign-in would.

The dashboard signs in with the authorization code flow and PKCE. A first sign-in creates the user with the
strongest role its groups map to, or with no role until an administrator grants one.

## When the provider is unreachable

Core members ask the provider every 15 seconds. After a minute without an answer, the sign-in page shows the
password form again even when local sign-in is off, but only local administrators get in. A banner says so on every
page while it lasts. Once the provider answers again for a minute, the form goes away; sessions already open stay
open.

## The command line

```sh
amafu login                 # a local user's password
amafu login --sso           # the provider's device flow, in a browser on any device
amafu logout
```

`amafu login` keeps a personal token for 12 hours in `~/.config/amafu/token.json`, used whenever no `--token` or
`AMAFU_TOKEN` is given. Service accounts stay for automation.

## Recovery

When no administrator can sign in, type `recover` and Enter on any core member's console. It prints a one-time
setup code that creates a local administrator, or makes an existing local account an administrator with a new
password.
