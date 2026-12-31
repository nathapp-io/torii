#!/bin/sh
# Sends an alert of torii to a Telegram chat. It needs curl and jq.
#   command = ["/path/to/telegram.sh", "/path/to/token-file", "<chat id>"]
# The file holds the bot's token and nothing else, and only its owner may read it.
set -eu

token=$(cat "$1")
text=$(jq -r .text)
# The address holds the token. On the command line others could see it.
printf 'url = "https://api.telegram.org/bot%s/sendMessage"\n' "$token" |
    curl --silent --show-error --fail --max-time 8 --config - \
        --data-urlencode "chat_id=$2" --data-urlencode "text=$text"
