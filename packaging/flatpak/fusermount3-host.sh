#!/bin/sh
# Flatpak-only fusermount3 wrapper that delegates to the host fusermount3 so
# FUSE phone storage mounts work inside the sandbox and appear on the host.
if [ -n "${_FUSE_COMMFD:-}" ]; then
  exec flatpak-spawn --host --forward-fd="$_FUSE_COMMFD" --env="_FUSE_COMMFD=$_FUSE_COMMFD" fusermount3 "$@"
fi
exec flatpak-spawn --host fusermount3 "$@"
