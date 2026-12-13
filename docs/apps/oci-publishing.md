# Publishing a sandboxed app (OCI + cosign)

A sandboxed app is an OCI artifact in a registry, signed with cosign, and
listed with its public key in a repository file (decisions
[0035](../decisions/0035-oci-app-artifacts.md),
[0036](../decisions/0036-app-signatures.md)). The box checks the signature
with the repository's key before it downloads the payload, and again at
every launch.

## 1. The manifest

`manifest.json`, the artifact's config blob ([schema](oci-manifest.schema.json)):

```json
{
  "schemaVersion": 1,
  "id": "org.example.player",
  "version": "1.4.2",
  "name": "Example Player",
  "entrypoint": ["/app/bin/player"],
  "arch": "x86_64",
  "min_api": { "ui": 1, "lifecycle": 1 },
  "permissions": ["network"],
  "limits": { "memory_mib": 256, "pids": 64 },
  "color": "#6A4BC4",
  "mono": "Ex"
}
```

Unknown keys and unknown permissions are refused. Permissions in v1:
`network`, `storage.shared.media:ro`, `storage.shared.media:rw`,
`apps.install` (an app store: [`org.matte.apps.v1`](api.md#orgmatteappsv1)), `gpu`
(OpenGL ES and VA-API on the box's GPU: [decision
0037](../decisions/0037-app-sandbox.md)). Check a
manifest before publishing with `matte-appctl pack` (it refuses what a box
would).

## 2. The payload

A tar of the container's `/`, zstd-compressed. Only your files: no
`/data`, `/cache`, `/tmp`, `/proc`, `/dev`, `/run`, `/sys` (the system
mounts those). The box has no libraries to offer, so link statically (or
bring your own `ld.so` and libraries):

```sh
RUSTFLAGS="-C target-feature=+crt-static" \
  cargo build --release --target x86_64-unknown-linux-gnu
mkdir -p payload/app/bin && cp target/x86_64-unknown-linux-gnu/release/player payload/app/bin/
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 -C payload -cf - . | zstd -19 -o payload.tar.zst
```

## 3. Push with oras

```sh
oras push ghcr.io/example/player:1.4.2 \
  --artifact-type application/vnd.matte.app.v1 \
  --config manifest.json:application/vnd.matte.app.config.v1+json \
  payload.tar.zst:application/vnd.matte.app.payload.v1.tar+zstd \
  banner.png:application/vnd.matte.app.banner.v1+png
```

`banner.png` is optional: Home's tile, a 16:9 PNG (1 MiB at most; 640x360
is plenty). Without it the tile is the manifest's `color` and `mono`.

## 4. Sign with cosign

Key-based, no transparency log (the box checks offline), simple signing
format:

```sh
cosign generate-key-pair             # once: cosign.key (secret), cosign.pub
DIGEST=$(oras resolve ghcr.io/example/player:1.4.2)
cosign sign --key cosign.key --tlog-upload=false --new-bundle-format=false \
  --use-signing-config=false ghcr.io/example/player@$DIGEST
```

Always sign by digest. With cosign 3, `--new-bundle-format=false` and
`--use-signing-config=false` matter: the box reads simple signing, and
refuses a bundle-only signature with that reason; without the second,
cosign 3 refuses `--tlog-upload=false`. cosign 3.1 says simple signing
will go in a future version (decision 0036).

Then point `latest` at it: the App Store installs what `latest` is (by
its digest).

```sh
oras tag ghcr.io/example/player:1.4.2 latest
```

### Several architectures

Build, push and sign one artifact per architecture (each with its `arch`
in the manifest, under its own tag), then push an OCI index of them and
point the version and `latest` at it; a box takes its own (decision 0035).
[DimMarr/matte-jellyfin's release workflow](https://github.com/DimMarr/matte-jellyfin/blob/main/.github/workflows/release.yml)
does exactly this.

```sh
for arch in x86_64 aarch64; do       # manifest-<arch>.json says that arch
  oras push ghcr.io/example/player:1.4.2-$arch ...   # as above
  cosign sign ... ghcr.io/example/player@$(oras resolve ghcr.io/example/player:1.4.2-$arch)
done
cat > index.json <<'JSON'
{ "schemaVersion": 2,
  "mediaType": "application/vnd.oci.image.index.v1+json",
  "artifactType": "application/vnd.matte.app.v1",
  "manifests": [
    { "mediaType": "application/vnd.oci.image.manifest.v1+json",
      "digest": "sha256:<x86_64 digest>", "size": <its size>,
      "platform": { "architecture": "amd64", "os": "linux" } },
    { "mediaType": "application/vnd.oci.image.manifest.v1+json",
      "digest": "sha256:<aarch64 digest>", "size": <its size>,
      "platform": { "architecture": "arm64", "os": "linux" } } ] }
JSON
oras manifest push --media-type application/vnd.oci.image.index.v1+json \
  ghcr.io/example/player:1.4.2 index.json
oras tag ghcr.io/example/player:1.4.2 latest
```

`oras manifest fetch --descriptor <ref>` prints a manifest's digest and
size. Sign the manifests, not the index: the box checks the one it
installs.

## 5. List it with its key

The repository file (`matte-repo.toml`, format 2), with the store's
fields ([The repository](repository.md)):

```toml
format = 2
name = "Example"

[[apps]]
id = "org.example.player"
oci = "ghcr.io/example/player"
name = "Example Player"
summary = "Plays examples."
color = "#6A4BC4"
keys = [{ id = "2026-12", pem = """
-----BEGIN PUBLIC KEY-----
...cosign.pub...
-----END PUBLIC KEY-----
""" }]
```

Rotate by adding a key next to the old one; revoke with
`revoked = true` (apps signed only with it stop launching until they are
released again).

## Checking

```sh
matte-appctl inspect ghcr.io/example/player:1.4.2 --repo matte-repo.toml
```

fetches the manifest, the signature and the config blob (never the
payload) and says whether the signature verifies with the repository's
key. `tools/cosign-interop.sh` does the whole round trip with real `oras`
and `cosign` against a local registry.

## During development

`matte-appctl keygen <dir>` and `matte-appctl pack ... --key <dir>/key.pem`
make the same artifact (cosign's simple signing, a P-256 key) into an OCI
layout, installable with `matte-appctl install oci:<dir>:<tag> --repo
<file>`. `tools/make-oci-sample.sh` does it for `examples/oci-hello`.
