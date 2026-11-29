#!/usr/bin/env bash
# E2E wrapper: logs every submit and refuses once 3 have gone through (user-approved cap).
E=$HOME/.local/share/kaggle-harness-e2e
if [ "$1" = competitions ] && [ "$2" = submit ]; then
  n=$(cat "$E/submits.count" 2>/dev/null || echo 0)
  echo "$(date -Is) submit #$((n+1)) args: $*" >> "$E/submits.log"
  if [ "$n" -ge 3 ]; then echo "E2E: submit blocked (cap of 3 reached)" >&2; exit 3; fi
  case "$3" in spaceship-titanic) ;; *) echo "E2E: submit blocked (only spaceship-titanic)" >&2; exit 3;; esac
  echo $((n+1)) > "$E/submits.count"
fi
exec "${HK_REAL_KAGGLE:-$(command -v kaggle)}" "$@"
