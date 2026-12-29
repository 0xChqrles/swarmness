#!/bin/bash
# Stands in for `osascript` and `notify-send`: it shows nothing, notes the title and the text, and fails.
echo "${*: -2:1} | ${*: -1}" >> "${0%/*}/shown"
exit 1
