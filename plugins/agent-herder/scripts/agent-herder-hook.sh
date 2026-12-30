#!/bin/sh
# Stable entry point. Change the parts in herder, not here: plugin changes
# require a new confirmation in Codex.
answer=
case "$(uname -s)" in
    Linux)
        export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
        pid=$(systemctl --user show agent-herder.service -p MainPID --value 2>/dev/null)
        case "$pid" in
            ''|0|*[!0-9]*) ;;
            *) answer=$(timeout 8 "/proc/$pid/exe" --hook 2>/dev/null) || answer= ;;
        esac
        ;;
    Darwin)
        uid=$(id -u)
        for domain in gui user; do
            service=$(launchctl print "$domain/$uid/com.bezrabotnyi.herder" 2>/dev/null) || continue
            program=$(printf '%s\n' "$service" | awk '
                !seen_state && /^[[:space:]]*state = / {
                    seen_state=1; running=($0 ~ /state = running$/)
                }
                !program && /^[[:space:]]*program = / {
                    sub(/^[[:space:]]*program = /, ""); program=$0
                }
                END { if (running) print program }
            ')
            case "$program" in
                /*/herder-http)
                    if [ -x "$program" ]; then
                        answer=$("$program" --hook 2>/dev/null) || answer=
                        break
                    fi
                    ;;
            esac
        done
        ;;
esac
if [ -z "$answer" ]; then
    answer='{}'
fi
printf '%s\n' "$answer"
