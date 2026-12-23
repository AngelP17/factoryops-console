#!/bin/sh
# Example on_change program: sends each alert to an ntfy topic (https://ntfy.sh).
# The alert text leaves your network, so use your own ntfy server if that matters.
#
# In devices.toml:  on_change = ["/usr/local/bin/notify.sh", "https://ntfy.example.com/plant"]
# Needs: jq, curl
set -eu
event=$(cat)
text=$(printf '%s' "$event" | jq -r '"\(.device) is \(.to): \(.reason)\(if .location then " (\(.location))" else "" end)"')
curl --fail --silent --show-error --max-time 8 --data-raw "$text" "$1" >/dev/null
