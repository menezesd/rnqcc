#!/usr/bin/env bash
# Meson configuration, host linking and C++ use the host toolchain. During
# the build every compile-only C invocation goes to rnqcc, including failures.
set -eu
if [[ -n ${RNQCC_LINUX_CC_LOG:-} ]]; then
    for flag in "$@"; do
        if [[ $flag == -c || $flag == -S ]]; then
            exec "$RNQCC_PROJECT_CC" "$@"
        fi
    done
fi
exec clang "$@"

