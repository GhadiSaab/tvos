# 0053: Sign-ins for private repositories and registries

**Decision.** The App Store can read private repositories and install from
private registries (issue #103). A *sign-in* is a host, a user name and a
password or token. appd keeps them; the App Store and `matte-appctl` hand
them over and never read them back.

**Where they are kept.** `/data/appd/credentials.json`, created with mode
0600 by appd (root), written whole and renamed. They are not settings:
settings.toml is read by every system process and listed in Diagnostics.

**Who uses them.**
- **appd**, for registry pulls (Inspect, Install): the reference's
  registry host picks the sign-in, sent as HTTP basic to the registry's
  token endpoint (`oci-client`'s `RegistryAuth::Basic`).
- **The App Store**, for a repository's file (`matte-repo.toml`) and its
  pictures: before each fetch it asks appd `Authorization(url)`, which
  answers a header only for an `https` URL whose host has a sign-in (never
  `http`, never a URL with a user in it). The token is in the Store's
  memory only for that request.

**GitHub is one sign-in.** Given for `github.com`, it also opens
`raw.githubusercontent.com` (repository files), `api.github.com` and
`ghcr.io` (packages). With an empty user name it is a token: `Authorization:
token …` for GitHub's files, and the user name `token` for ghcr.io, which
takes any. A fine-grained token with *Contents: read* on the repository
and *Packages: read* is enough.

**What the viewer sees.** App Store > Repositories lists the sign-ins
after the repositories ("ghcr.io · signed in", as whom), then *Add a
repository* and *Sign in*. Sign in asks, on the system keyboard, where,
the user name (empty for a GitHub token) and the password or token
(hidden, never logged). OK on a sign-in, then OK again, signs out. After a
sign-in, repositories that couldn't be read are read again.

**From the command line.** `matte-appctl login <host> [<user>]` reads the
secret from standard input (never from arguments, which show in `ps`);
`matte-appctl logout <host>`; `matte-appctl accounts` lists hosts and users.

**API.** `org.matte.appd.v1`: `SetCredential`, `RemoveCredential`,
`Credentials` (hosts and users only), `Authorization`. appd's socket is
root and the shell's group only (decision 0038), so sandboxed apps can't
call them.

**Not done.** Signatures are unchanged: a private app is still checked
with its repository's keys (decision 0036). Docker's `config.json` is not
read; there is no keyring or TPM: the data partition is the box's own.
