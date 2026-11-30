#!/usr/bin/env bash
#
# Scheduled entry point for the backup drill.
#
# `backup.sh` is the drill and stays pure: it takes no notification
# responsibility, so a manual run and the scheduled one test the same thing.
# This wrapper adds what a scheduled run needs — the output lands in a log a
# human can read, and a failure pages the operator.
#
# Usage:
#   deploy/vps/backup-drill.sh [--url URL] [--keep] [--retain DAYS] [--output DIR]
#
# Every argument is passed to backup.sh unchanged, so the scheduled run and a
# manual one accept the same options; `--output` defaults to the wrapper's own
# directory so the dump sits beside the log. A `--self-test` that fails is a real
# failure and is reported: it means the drill can no longer tell a good restore
# from a bad one.
#
# The report goes through `backup_alert`, which reads OPS_ALERT_TO and the
# message provider from the environment. Without them the page is skipped and
# the drill's own exit status still stands.

set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
output_dir="${NATA_BACKUP_OUTPUT_DIR:-/var/lib/nata/backups}"
log_file="$output_dir/drill.log"
alert_binary="${NATA_BACKUP_ALERT_BINARY:-/srv/nata/current/bin/backup_alert}"

mkdir -p "$output_dir"

# The log and the dump belong together, so the wrapper's directory is the
# drill's `--output` unless the caller named one. Without this the log lands in
# one place and the dump in `./tmp`, and the page points at a log beside a dump
# that is not there.
args=("$@")
if ! printf '%s\n' "${args[@]}" | grep -qx -- '--output'; then
  args+=(--output "$output_dir")
fi

# The drill prints to the console and to the log at once, so the page can quote
# the reason instead of guessing it. The log is overwritten each run: only the
# last run's reason is worth reading, and a growing directory is one more thing
# to prune. A failed run keeps its dump (`--retain` only prunes on a pass), so
# the log is not the only artefact left behind.
"$here/backup.sh" "${args[@]}" 2>&1 | tee "$log_file"
status="${PIPESTATUS[0]}"

if [ "$status" -ne 0 ]; then
  echo "the drill failed; reporting it to the operator" >&2

  if ! "$alert_binary" --log "$log_file"; then
    echo "the report could not be sent: $alert_binary failed" >&2
  fi
fi

exit "$status"
