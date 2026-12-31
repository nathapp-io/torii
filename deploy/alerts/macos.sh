#!/bin/sh
# Shows an alert of torii as a notification on this Mac. For `command` under
# [alerts] in the config, on a torii that runs as the user who is signed in, as
# the one of deploy/install-service.sh does.
set -eu

text=$(plutil -extract text raw -o - -)
# As an argument, so that nothing in the text is read as a part of the script.
osascript \
    -e 'on run argv' \
    -e 'display notification (item 1 of argv) with title "torii" sound name "Submarine"' \
    -e 'end run' \
    "$text"
