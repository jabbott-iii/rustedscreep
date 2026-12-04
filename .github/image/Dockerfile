# rustedscreep's release files as a container image (docs/RELEASE.md, "The container image";
# ADR-034 amendment 2): the files of deploy/ at a release tag, in /rustedscreep, and nothing else.
# It holds no shell and no program, so it runs nothing. Copy the files out of it instead, for
# example from another Dockerfile:
#
#     COPY --from=ghcr.io/jabbott-iii/rustedscreep:<version> /rustedscreep/ <dir>/
#
# build.sh, next to this file, builds it with the folder of deploy/'s files as the build context.
#
# There is no `# syntax=` line on purpose: BuildKit's own Dockerfile frontend then parses this
# file, so the build pulls no frontend image that build.sh has not pinned.
FROM scratch

ARG VERSION
ARG REVISION
ARG SOURCE
ARG DESCRIPTION

LABEL org.opencontainers.image.title="rustedscreep" \
      org.opencontainers.image.description="$DESCRIPTION" \
      org.opencontainers.image.version="$VERSION" \
      org.opencontainers.image.revision="$REVISION" \
      org.opencontainers.image.source="$SOURCE" \
      org.opencontainers.image.licenses="MIT"

COPY . /rustedscreep/
