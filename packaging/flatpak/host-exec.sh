#!/bin/sh
# Flatpak-only wrapper that delegates host CLI tools via org.freedesktop.Flatpak.
exec flatpak-spawn --host "$(basename "$0")" "$@"
