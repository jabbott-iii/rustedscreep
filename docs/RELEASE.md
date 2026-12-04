# Releases

A release is a version tag, `v<version>`, pushed to GitHub. The tag starts the release workflow
(`.github/workflows/release.yml`, ADR-034), which publishes one version in four places. It builds no code: it
ships `deploy/` exactly as committed at the tag, and the container image only wraps those files.

## What a release publishes

- **crates.io:** the workspace's three crates, `rustedscreep-consts`, `rustedscreep-core`, and `rustedscreep-wasm`, at
  the workspace's version. crates.io keeps every version it takes. A broken one can be yanked (hidden from new
  dependency resolution) but never deleted or replaced.
- **A GitHub release:** the files in `deploy/` and nothing else. These are `main.js` and the wasm's base64 text modules
  (`rustedscreep_wasm.js`, then `rustedscreep_wasm_1.js` and so on when needed; the wasm is compressed with DEFLATE
  before the base64, ADR-040, and ADR-028 splits the text across modules of at most 905709 bytes each). The release notes give the build ID from `main.js` and each file's SHA-256 sum.
- **The GitHub Container Registry:** the same files as a container image, `ghcr.io/jabbott-iii/rustedscreep:<version>`,
  also tagged `latest` unless the version is a pre-release (ADR-034 amendment 2; below, "The container image").
- **The Steam Workshop of Screeps: World** (app 464350): the same files, as one Workshop item. That Workshop is "Server
  Mods & Bots": it holds bots and mods for private, self-hosted servers, not code for the MMO (V318). Each release
  also sets the item's preview image and its description from `.github/workshop/` (below, "The Workshop page").

### Why the release ships `deploy/` instead of a fresh build

Any push to `main` uploads `deploy/` to the MMO through the GitHub link (ADR-012). So `deploy/` at a commit on `main` is
the code the MMO received from that commit, and the release ships those same bytes.

A build in the workflow would need the pinned wasm-bindgen CLI and binaryen. Its build ID would also differ: `npm run
stage` names the commit it built from, plus `-dirty` for uncommitted changes. The tag itself deploys nothing, since
the GitHub link follows `main`, not tags.

### Before a private server runs it

Only the MMO's support for the wasm features this build uses has been probed (ADR-002, V72). A private server's Node
may reject them, so PS1 (the private track's first phase) probes a server before the bot is run there. Whether the
Steam client's private server loads these files as a Workshop bot is unverified (VERIFICATION_LOG §E).

## The container image

The image holds `deploy/`'s files at the tag, in `/rustedscreep`, and nothing else. It is built `FROM scratch` (an
empty image), so it has no shell and no program, and runs nothing. It is a way to fetch a release's files with a
container tool: a private server's own image, for example, can copy them in from another Dockerfile:

```dockerfile
COPY --from=ghcr.io/jabbott-iii/rustedscreep:0.3.0 /rustedscreep/ /bots/rustedscreep/
```

- **Where it comes from:** `.github/image/`. Its `Dockerfile` copies the files in, and `build.sh` builds it for
  linux/amd64 and linux/arm64. The image holds the same files for both platforms, but a build that copies from it
  looks for its own platform, so an image for one platform alone would fail on the other.
- **What it says about itself:** labels and annotations in the Open Container Initiative's format (`org.opencontainers.image.*`) give
  its version, the commit, the repository, the MIT license, and a description with the build ID. The registry shows
  the description and links the package to this repository (V594, V596).
- **The same image every time:** every time in it, including each file's, is the tagged commit's time
  (`SOURCE_DATE_EPOCH`, V595), and it has no provenance or SBOM attestation, which would record when it was built. So a
  job run again pushes an image with the same digest, and a published version is not changed. This is inferred from
  BuildKit's documentation: no two runs have been compared yet.
- **Built by a pinned BuildKit:** the runner's Docker Engine 28 cannot keep a multi-platform image in its own store
  (V593), so `build.sh` runs the build in a BuildKit container from `moby/buildkit:v0.35.1`, pinned by digest.
- **To build it yourself,** from the repository's root, with docker and the buildx plugin: `.github/image/build.sh
  deploy <version> <build ID>` builds it and pushes nothing. Tags after the build ID push the image under each tag.

## The Workshop page

The Workshop item's preview image and description live in `.github/workshop/` and are uploaded with every release
(ADR-034 amendment 1):

- **`preview.svg`** is the image's source. `node js/tools/workshop.mjs preview` renders it to **`preview.png`** with a
  local headless Chrome (set `CHROME` to its program if it is not `google-chrome` or `chromium`). Commit both: the
  release uploads the PNG and builds nothing. The PNG must stay under 1 MB (V497); it is a 1024-pixel square.
- **`description.bbcode`** is the description, in Steam's formatting tags (`[h2]`, `[list]`, `[*]`, `[url=...]`, V500).
  The release fills in `{{VERSION}}`, `{{BUILD}}`, `{{TAG}}`, and `{{REPO}}`, and joins the lines into one line,
  since it is not known how SteamCMD reads a line break or an escape inside the item file (V501). So write no double
  quote and no backslash, and start each heading, list, and item on its own line. The filled text must fit in 8000
  bytes (V499).
- `node js/tools/workshop.mjs check` checks both files, the description filled with long sample values, and `npm run
  test` runs the same checks.

Its status line (which roadmap phases have passed) and its feature list are written by hand. Update them when a phase
passes or a feature changes, before the release that ships it.

## Making a release

1. **Raise the version.** In the root `Cargo.toml`, change `[workspace.package]`'s `version`, plus the `version` of
   `rustedscreep-consts` and of `rustedscreep-core` in `[workspace.dependencies]`. The published crates name each
   other by those versions. Run `npm run check`; its cargo commands also bring `Cargo.lock` up to date. The workflow
   builds with `--locked`, so a stale lock fails it instead of being rewritten.
2. **Stage a plain build** (one with no features). `npm run stage` writes it to `deploy/`. The workflow's gate refuses
   a feature build such as `+profiler`.
3. **Commit and push to `main`.** This is a live MMO deploy (ADR-012). Wait for the deploy checks (the `/deploy`
   skill, step 8) before tagging.
4. **Tag that commit and push the tag:**

   ```bash
   make release VERSION=v0.1.0
   ```

   The root `Makefile` first checks what the gate will, because the tag ruleset (below) keeps a pushed tag from being
   moved or deleted:
   - `VERSION` is `v` followed by HEAD's workspace version;
   - HEAD's `deploy/` holds a plain build;
   - HEAD is on the remote's `main`;
   - the remote does not already have the tag.

   `DRY_RUN=1` runs only the checks and prints the tag and the push. `REMOTE=` names a remote other than `origin`.
   Without `make`, the commands are:

   ```bash
   git tag -a v0.1.0 -m "rustedscreep 0.1.0"
   ```

   ```bash
   git push origin refs/tags/v0.1.0
   ```

A version with a hyphen, such as `v0.2.0-rc.1`, is a pre-release. GitHub marks its release that way and never makes it
"latest". crates.io publishes it as a pre-release version.

One release runs at a time. GitHub keeps only the newest run waiting behind it, so push the next tag once the
previous release has finished.

## The workflow

1. **`gate`** stops the run unless:
   - the tag is `v` plus `[workspace.package]`'s version;
   - its commit is on `main`;
   - and `deploy/` holds `main.js` and at least one `rustedscreep_wasm*.js`, with a build record (the `const BUILD`
     line that `npm run stage` writes) that names no features.

   Its outputs are the version, whether it is a pre-release, and the build ID.
2. **`check`** runs:
   - `cargo fmt --check`;
   - both clippy lints (native, and wasm with `-D warnings`);
   - the native tests;
   - and `node js/tools/smoke.mjs deploy base64`, which boots `deploy/`'s own files in the sandbox, as the GitHub link
     delivers them.

   Then it uploads `deploy/` for the later jobs, builds the container image without pushing it (so a build that fails
   stops the release before anything is published), and prepares the Workshop page (below, under `workshop`). This is a subset of `npm run check`, which also builds the wasm and runs
   the tool tests and every sandbox sim. This repository has no CI workflow apart from CodeQL, so run the full gate
   before tagging.
3. **`crates`**, in the `crates-io` environment, runs `cargo publish --workspace --locked` with `CARGO_REGISTRY_TOKEN`.
   - cargo packages and builds every crate before it uploads any, then publishes them in dependency order: consts,
     then core, then wasm.
   - It goes first because crates.io refuses things no check here sees, such as a bad manifest field. A refusal then
     stops the release with nothing else out.
   - A crate whose version crates.io already has is left out, so a failed attempt can run again.
   - An attempt that crates.io stops with `status 429` (too many new crates; it takes 5 at once, then one every 10
     minutes) waits 10 minutes and tries again. One that times out waiting for the index waits 1 minute. Either way,
     at most 6 attempts.
4. Once every crate is on crates.io, three jobs run at the same time:
   - **`release`**, in the `release` environment with `contents: write`, makes the GitHub release as a draft with
     `deploy/`'s files, and then publishes it. That way the newest release's files are never half there. A draft
     left by a failed attempt is filled again; a published release is never changed.
   - **`image`**, in the `release` environment too, with `packages: write`, logs in to `ghcr.io` with the job's
     `GITHUB_TOKEN` and runs `.github/image/build.sh`, which pushes the image under the version and, unless it is a
     pre-release, `latest` (above, "The container image"). The login is removed when the step ends.
   - **`workshop`**, in the `steam-workshop` environment, runs SteamCMD (Valve's command-line Steam client) in the
     `steamcmd/steamcmd:ubuntu-22` image, pinned by digest (V322). That image has no Node, so the `check` job
     prepares the Workshop page for it: `node js/tools/workshop.mjs page` fills the description for this version,
     checks it and the preview, and uploads both as the artifact `workshop-page`.
     - It writes the account's saved login to `$HOME/Steam/config/config.vdf`, then runs
       `steamcmd +login <account> +workshop_build_item item.vdf +quit` with no terminal, so a login that wants a
       password or a code fails instead of waiting (V320).
     - `item.vdf` (V319) names app 464350, `deploy/`'s files as the item's content folder, the preview image, the
       description, and a change note with the version, the build ID, and the GitHub release's address. The job
       checks the description again first: one line, at most 8000 bytes, with no double quote or backslash.
     - The variable `STEAM_WORKSHOP_ITEM_ID` says which item to upload to. The job reads it before it logs in:
       - **An id** (digits only) updates that item's files, preview image, description, and change note, leaving its
         title and visibility as they are on Steam (V502: the file sets only the keys it gives). A description
         edited on Steam by hand is replaced by the next release's.
       - **`new`** makes a new item: private (visibility 2, V321), titled `rustedscreep`. The job then prints the new
         id, which you store in the variable in place of `new`. Until you do, every release makes another item.
       - **Unset or anything else** fails the job before it logs in, so nothing is uploaded. Set the variable, then
         re-run the job. GitHub's docs do not say whether a re-run reads a variable changed since the run (V599). If
         the re-run fails the same way, the next version's release uploads the item.
     - Why an unset variable stops the job (ADR-034 amendment 3): the job used to make a new item whenever the
       variable read empty. The v0.3.0 release made a second item because the first item's id was stored as a
       secret, which the job does not read. An id stored as a secret, under another name, or in another environment
       reads as empty, with no error (V598). A stopped job can be re-run. A duplicate item has to be deleted on Steam by hand, and anyone
       subscribed to it loses it.
     - The login file is deleted when the step ends.

Re-run a failed job once its cause is fixed. A crate version crates.io has, a published GitHub release, and an
uploaded Workshop version cannot be taken back. A pushed image can be deleted from the package's settings, but others
may have pulled it. The next version mends a broken release.

## Setting it up, once

The repository holds no secret. The workflow names only these:

| Name | Kind | Environment | What it is |
| :- | :- | :- | :- |
| `CARGO_REGISTRY_TOKEN` | secret | `crates-io` | A crates.io API token with the scopes `publish-new` and `publish-update`, limited to the crates `rustedscreep-*` |
| `STEAM_USERNAME` | secret | `steam-workshop` | The Steam account that uploads the Workshop item |
| `STEAM_CONFIG_VDF` | secret | `steam-workshop` | That account's SteamCMD `config.vdf`, base64-encoded (gzip-compressed first or not), saved after a login with Steam Guard (Steam's two-factor check) |
| `STEAM_WORKSHOP_ITEM_ID` | variable | `steam-workshop` | The item's id, or `new` for the first release, which makes the item. Store it under the environment's variables, not its secrets: the job reads only the variable, and fails when it is unset |

1. **Environments** (Settings → Environments): make `crates-io`, `release`, and `steam-workshop`. Under "Deployment
   branches and tags", allow only tags that match `v*`.
   - A required reviewer on `crates-io` makes the whole release wait for approval before anything is published,
     since the other publishing jobs wait for the crates.
   - One on `release` holds the GitHub release and the container image, and one on `steam-workshop` holds only the
     Workshop job.
2. **Who may tag** (Settings → Rules → Rulesets): add a tag ruleset for `v*` that lets only you create tags, and that
   blocks updating and deleting them. The gate is a step of the tagged commit's own workflow, so anyone who can push a
   `v*` tag can reach the environments' secrets.
3. **The crates.io token:** crates.io → Account Settings → API Tokens, with `publish-new` and `publish-update`, and
   the crates limited to `rustedscreep-*`. Store it as `CARGO_REGISTRY_TOKEN` in `crates-io`. Once the three crates
   exist, crates.io's trusted publishing (a short-lived token that crates.io issues to this workflow, with no stored
   secret) can replace it. Until then the token needs `publish-new`, since trusted publishing cannot create a crate.
4. **The Steam login,** on a trusted machine. Log in once with SteamCMD as the uploading account: `steamcmd +login
   <account> +quit`, with its password and Steam Guard code. Then store the file it saves, base64-encoded, as
   `STEAM_CONFIG_VDF`. You may gzip-compress it before the base64 or not: the job decompresses gzip data and takes
   anything else as it is (V597).
   - SteamCMD keeps the file in its Steam folder, as `config/config.vdf`. In the image the workflow uses, that is
     `$HOME/Steam/config/config.vdf` (V320). On Linux, uncompressed:

     ```bash
     base64 -w0 ~/Steam/config/config.vdf
     ```

     Or compressed, which is smaller:

     ```bash
     gzip -c ~/Steam/config/config.vdf | base64 -w0
     ```

   - Paste the base64 text as the secret, not the file itself: the job refuses text that is not base64.
   - The file holds a login token for the whole Steam account, not only for uploads. Keep the tag ruleset of step 2.
   - The token can expire. A failed login in the `workshop` job means logging in again and replacing the secret.
   - It is not verified whether the account must own Screeps: World to upload to its Workshop (VERIFICATION_LOG §E).
5. **The first Workshop item:** set the variable `STEAM_WORKSHOP_ITEM_ID` to `new` in `steam-workshop` (Settings →
   Environments → `steam-workshop` → Environment variables). The first release then makes the item private, with its
   preview image and description. Replace `new` with the id it prints, or the next release makes another item.
   On Steam, check that the description's headings and lists render (V500 is inferred), choose its category tags, and
   set it public when ready.
6. **The SteamCMD image:** the digest in `release.yml` pins the `ubuntu-22` tag as of 2026-11-23 (V322). SteamCMD
   updates itself when it starts, so an older image still uploads with the current client. To move the pin, read the
   tag's current digest:

   ```bash
   curl -s https://hub.docker.com/v2/repositories/steamcmd/steamcmd/tags/ubuntu-22 | jq -r .digest
   ```
7. **The container package:** the first release's `image` job makes the package `rustedscreep` on the GitHub
   Container Registry. It is linked to this repository, but private, as every new package is (V596). On GitHub, open
   the package (your profile → Packages → rustedscreep), and under "Package settings" change its visibility to public.
   It needs no secret: the job's own `GITHUB_TOKEN` pushes it.
8. **The BuildKit image:** `.github/image/build.sh` pins `moby/buildkit` v0.35.1 by digest (V593). To move the pin,
   read the new tag's digest (the command below reads v0.35.1's) and change the tag and the digest together:

   ```bash
   curl -s https://hub.docker.com/v2/repositories/moby/buildkit/tags/v0.35.1 | jq -r .digest
   ```
