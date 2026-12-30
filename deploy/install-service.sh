#!/usr/bin/env bash
# Installs torii as a launchd user service, or removes it with `uninstall`.
# Safe to run again. The torii home is $TORII_HOME, or ~/.torii.
set -euo pipefail

label=io.torii
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
home=${TORII_HOME:-$HOME/.torii}
plist=$HOME/Library/LaunchAgents/$label.plist
domain=gui/$(id -u)

fail() {
    echo "install-service: $*" >&2
    exit 1
}

# Stops the service if it is loaded, and waits until launchd has let go of it.
unload() {
    launchctl print "$domain/$label" >/dev/null 2>&1 || return 0
    launchctl bootout "$domain/$label"
    for _ in $(seq 50); do
        launchctl print "$domain/$label" >/dev/null 2>&1 || return 0
        sleep 0.2
    done
    fail "the running service did not stop"
}

install_service() {
    cargo build --release --locked --manifest-path "$repo/Cargo.toml"
    local built=${CARGO_TARGET_DIR:-$repo/target}/release/torii

    mkdir -p "$home/bin" "$home/logs" "$HOME/Library/LaunchAgents"
    chmod 700 "$home"
    # Renamed into place, so a running binary is never written over.
    install -m 755 "$built" "$home/bin/torii.new"
    mv -f "$home/bin/torii.new" "$home/bin/torii"
    if [[ ! -e $home/config.toml ]]; then
        install -m 600 "$repo/config.example.toml" "$home/config.toml"
        echo "wrote $home/config.toml from the example; edit it, then run this again"
    fi

    unload
    install -m 644 "$repo/deploy/$label.plist" "$plist"
    # The whole array is rebuilt: `plutil -replace` on an array index inserts
    # a new element instead of replacing the placeholder.
    plutil -remove ProgramArguments "$plist"
    plutil -insert ProgramArguments -array "$plist"
    plutil -insert ProgramArguments.0 -string "$home/bin/torii" "$plist"
    plutil -insert ProgramArguments.1 -string serve "$plist"
    plutil -replace EnvironmentVariables.TORII_HOME -string "$home" "$plist"
    plutil -replace StandardOutPath -string "$home/logs/torii.out.log" "$plist"
    plutil -replace StandardErrorPath -string "$home/logs/torii.err.log" "$plist"
    launchctl bootstrap "$domain" "$plist"
    echo "installed $label, $("$home/bin/torii" --version); binary $home/bin/torii, logs $home/logs/"
}

uninstall_service() {
    unload
    rm -f "$plist" "$home/bin/torii"
    echo "removed $label; $home is left in place"
}

[[ $home == /* ]] || fail "TORII_HOME must be an absolute path"
case "$#:${1:-}" in
    0:) install_service ;;
    1:uninstall) uninstall_service ;;
    *) fail "usage: install-service.sh [uninstall]" ;;
esac
