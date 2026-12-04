#!/usr/bin/env bash
# Builds rustedscreep's container image (docs/RELEASE.md, "The container image"; ADR-034
# amendment 2) from a folder that holds deploy/'s files. Run it from the repository's root:
#
#     .github/image/build.sh <folder> <version> <build ID> [<image:tag>...]
#
# The image is the Dockerfile next to this script: FROM scratch, with the folder's files in
# /rustedscreep, for linux/amd64 and linux/arm64. Its labels, and the annotations on its index
# (the list of its per-platform images), carry the metadata the GitHub Container Registry shows
# (V594). Every time in it is HEAD's commit time: SOURCE_DATE_EPOCH, with each file's time
# rewritten to it (V595). So the same commit and files build the same image, and a release job
# run again pushes the image it pushed before.
#
# With no tag, it builds into an OCI archive (the registry's format, as a file) that it then
# deletes: the release workflow's check job runs it this way, so that a build that fails stops
# the release before anything is published. With tags, it pushes the image under each one, so
# log in to the registry first.
#
# It needs docker with the buildx plugin, 0.12 or later (for --annotation, V594). The build runs
# in a BuildKit container from the image pinned below, by digest, as release.yml pins its own
# images: Docker Engine 28's own image store cannot hold a multi-platform image (V593).
set -euo pipefail

if [ $# -lt 3 ]; then
  echo "usage: $0 <folder> <version> <build ID> [<image:tag>...]" >&2
  exit 1
fi
folder=$1
version=$2
build=$3
shift 3

if [ ! -f "$folder/main.js" ]; then
  echo "error: $folder has no main.js: give the folder that holds deploy/'s files" >&2
  exit 1
fi

# moby/buildkit v0.35.1 (V593).
buildkit=moby/buildkit:v0.35.1@sha256:baf6138eb8c37644800c7c913fba051e840ebb9ba13eaf92d92ef9a1712d0b4c
platforms=linux/amd64,linux/arm64

SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)
export SOURCE_DATE_EPOCH
revision=$(git rev-parse HEAD)
source="${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-jabbott-iii/rustedscreep}"
# The registry shows at most 512 characters of it (V594). It has no comma, in case buildx reads
# an --annotation value as a comma-separated list.
description="rustedscreep $version (build $build): the release files of a Screeps: World bot in Rust and WebAssembly. main.js and its wasm modules are in /rustedscreep. The image runs nothing; copy the files out of it."

builder="rustedscreep-image-$$"
out=$(mktemp -d)
trap 'docker buildx rm "$builder" > /dev/null 2>&1 || true; rm -rf "$out"' EXIT
docker buildx create --name "$builder" --driver docker-container --driver-opt "image=$buildkit" > /dev/null

# No provenance or SBOM attestations: each adds an entry for the platform unknown/unknown to the
# index, and provenance records when the build ran, so the same commit would no longer build the
# same image.
args=(
  --builder "$builder"
  --platform "$platforms"
  --file .github/image/Dockerfile
  --provenance=false
  --sbom=false
  --build-arg "VERSION=$version"
  --build-arg "REVISION=$revision"
  --build-arg "SOURCE=$source"
  --build-arg "DESCRIPTION=$description"
  --annotation "index:org.opencontainers.image.description=$description"
  --annotation "index:org.opencontainers.image.source=$source"
  --annotation "index:org.opencontainers.image.licenses=MIT"
  --annotation "index:org.opencontainers.image.version=$version"
  --annotation "index:org.opencontainers.image.revision=$revision"
)

if [ $# = 0 ]; then
  docker buildx build "${args[@]}" --output "type=oci,dest=$out/image.tar,rewrite-timestamp=true" "$folder"
  echo "Built the image of $version for $platforms, not pushed."
else
  for tag in "$@"; do
    args+=(--tag "$tag")
  done
  docker buildx build "${args[@]}" --metadata-file "$out/metadata.json" --output "type=registry,rewrite-timestamp=true" "$folder"
  digest=$(sed -n 's/.*"containerimage\.digest": *"\(sha256:[0-9a-f]*\)".*/\1/p' "$out/metadata.json")
  echo "Pushed $* as ${digest:-an image whose digest the metadata file does not give}."
fi
