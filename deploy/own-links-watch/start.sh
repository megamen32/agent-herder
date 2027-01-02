#!/bin/sh
# %D was introduced in systemd 256. Resolve the same user data directory
# from the inherited environment when running on earlier versions.
set -eu
data_home=${XDG_DATA_HOME:-"$1/.local/share"}
case "$data_home" in
    /*) ;;
    *) data_home="$1/.local/share" ;;
esac
directory=$data_home/agent-herder/helpers/own-links-watch
cd "$directory"
exec /usr/bin/python3 "$directory/watch.py" >>"$directory/watch.log" 2>&1
