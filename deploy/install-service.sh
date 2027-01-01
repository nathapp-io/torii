#!/usr/bin/env bash
# Installs torii as a launchd user service, or removes it with `uninstall`.
# `backup-daily <dir>` adds a daily backup to that folder, `backup-off` ends it.
# `check-on [<dir>]` adds a job that tells when torii is down, or when the folder
# has no fresh backup; `check-off` ends it.
# Safe to run again. The torii home is $TORII_HOME, or ~/.torii.
set -euo pipefail

label=io.torii
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
home=${TORII_HOME:-$HOME/.torii}
backup=$label.backup
check=$label.check
agents=$HOME/Library/LaunchAgents
domain=gui/$(id -u)

fail() {
    echo "install-service: $*" >&2
    exit 1
}

# Stops the job $1 if it is loaded, and waits until launchd has let go of it.
unload() {
    launchctl print "$domain/$1" >/dev/null 2>&1 || return 0
    launchctl bootout "$domain/$1"
    for _ in $(seq 50); do
        launchctl print "$domain/$1" >/dev/null 2>&1 || return 0
        sleep 0.2
    done
    fail "the running $1 did not stop"
}

# Loads the job $1 from its template, with the files $2 and $3 for its output and the
# command line that follows.
load() {
    local job=$1 out=$2 err=$3 plist=$agents/$1.plist at=0 argument
    shift 3
    unload "$job"
    install -m 644 "$repo/deploy/$job.plist" "$plist"
    # The whole array is rebuilt: `plutil -replace` on an array index inserts
    # a new element instead of replacing the placeholder.
    plutil -remove ProgramArguments "$plist"
    plutil -insert ProgramArguments -array "$plist"
    for argument in "$@"; do
        plutil -insert "ProgramArguments.$at" -string "$argument" "$plist"
        at=$((at + 1))
    done
    plutil -replace EnvironmentVariables.TORII_HOME -string "$home" "$plist"
    if [[ $job == "$label" ]]; then
        plutil -replace EnvironmentVariables.TORII_LOG_FILE \
            -string "$home/logs/torii.log" "$plist"
    fi
    plutil -replace StandardOutPath -string "$out" "$plist"
    plutil -replace StandardErrorPath -string "$err" "$plist"
    launchctl bootstrap "$domain" "$plist"
}

install_service() {
    cargo build --release --locked --manifest-path "$repo/Cargo.toml"
    local built=${CARGO_TARGET_DIR:-$repo/target}/release/torii

    mkdir -p "$home/bin" "$home/logs" "$agents"
    chmod 700 "$home"
    # Renamed into place, so a running binary is never written over.
    install -m 755 "$built" "$home/bin/torii.new"
    mv -f "$home/bin/torii.new" "$home/bin/torii"
    if [[ ! -e $home/config.toml ]]; then
        install -m 600 "$repo/config.example.toml" "$home/config.toml"
        echo "wrote $home/config.toml from the example; edit it, then run this again"
    fi

    load "$label" "$home/logs/torii.out.log" "$home/logs/torii.err.log" "$home/bin/torii" serve
    echo "installed $label, $("$home/bin/torii" --version); binary $home/bin/torii, logs $home/logs/"
}

# The service need not run: the command reads the database itself.
backup_daily() {
    local folder=$1
    [[ $folder == /* ]] || fail "the backup folder must be an absolute path"
    [[ -x $home/bin/torii ]] || fail "torii is not installed; run this without arguments first"
    "$home/bin/torii" backup --help >/dev/null 2>&1 ||
        fail "the installed torii is too old for this; run this without arguments first"
    mkdir -p "$home/logs" "$agents"
    load "$backup" "$home/logs/backup.log" "$home/logs/backup.log" "$home/bin/torii" backup "$folder" --keep 14
    echo "a backup to $folder every day at 03:30, the newest 14 are kept; log $home/logs/backup.log"
    echo "to make one now: launchctl kickstart $domain/$backup"
}

backup_off() {
    unload "$backup"
    rm -f "$agents/$backup.plist"
}

# Looks every five minutes, and now, which also shows whether it works.
check_on() {
    local words=(alerts check)
    if [[ $# == 1 ]]; then
        [[ $1 == /* ]] || fail "the backup folder must be an absolute path"
        words+=(--backups "$1")
    fi
    [[ -x $home/bin/torii ]] || fail "torii is not installed; run this without arguments first"
    "$home/bin/torii" alerts check --help >/dev/null 2>&1 ||
        fail "the installed torii is too old for this; run this without arguments first"
    TORII_HOME=$home "$home/bin/torii" "${words[@]}" ||
        fail "the check does not work, so it was not turned on"
    mkdir -p "$home/logs" "$agents"
    # What it finds is told; only what fails is worth a line in a log.
    load "$check" /dev/null "$home/logs/check.log" "$home/bin/torii" "${words[@]}"
    echo "a check every 5 minutes; log $home/logs/check.log"
}

check_off() {
    unload "$check"
    rm -f "$agents/$check.plist"
}

uninstall_service() {
    check_off
    backup_off
    unload "$label"
    rm -f "$agents/$label.plist" "$home/bin/torii"
    echo "removed $label; $home is left in place"
}

[[ $home == /* ]] || fail "TORII_HOME must be an absolute path"
case "$#:${1:-}" in
    0:) install_service ;;
    1:uninstall) uninstall_service ;;
    2:backup-daily) backup_daily "$2" ;;
    1:backup-off)
        backup_off
        echo "no daily backup any more; the backups are left in place"
        ;;
    1:check-on) check_on ;;
    2:check-on) check_on "$2" ;;
    1:check-off)
        check_off
        echo "nothing tells any more when torii is down"
        ;;
    *) fail "usage: install-service.sh [uninstall | backup-daily <dir> | backup-off | check-on [<dir>] | check-off]" ;;
esac
