#!/bin/bash
set -euo pipefail
umask 077
case "${1:-}" in -h|--help|-V|--version) exec npn "$@";; esac
export NPN_MANAGED_REDIS=1
args=("$@")
case "${args[0]:-}" in
  --wallet-file) args=("${args[@]:2}");;
  --wallet-file=*) args=("${args[@]:1}");;
esac
case "${args[0]:-}" in ""|start|tui) ;; *) exec npn "$@";; esac
data=${NPN_OPERATOR_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/npn-operator}/redis
mkdir -p "$data"
chmod 700 "$data"
# Each invocation has a new credential. No redis password in argv or saved TOML.
secret=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
[[ ${#secret} == 64 ]]
(
  cd "$data"
  exec redis-server - --bind 127.0.0.1 --set-proc-title no --loglevel warning \
    < <(sed 's|^dir /data$|dir .|' /etc/npn-redis.conf; printf '\nrequirepass %s\n' "$secret")
) >/dev/null 2>&1 &
cache=$!
cleanup() {
  trap - TERM INT EXIT
  if [[ -n "${app:-}" ]]; then kill -TERM "$app" 2>/dev/null || true; wait "$app" || true; fi
  kill -TERM "$cache" 2>/dev/null || true
  wait "$cache" || true
}
trap cleanup EXIT
trap 'exit 0' TERM INT
for attempt in {1..100}; do
  kill -0 "$cache" 2>/dev/null || break
  if [[ "$(REDISCLI_AUTH="$secret" redis-cli ping 2>/dev/null)" == PONG ]]; then break; fi
  sleep .05
done
if [[ "$(REDISCLI_AUTH="$secret" redis-cli ping 2>/dev/null)" != PONG ]]; then
  echo 'Could not start the local Redis cache. Check Docker memory, free space and wallet volume permissions. Keep the volume and reopen Start.command.' >&2
  exit 1
fi
export KORA_REDIS_URL="redis://:$secret@127.0.0.1:6379"
unset secret
npn "$@" <&0 &
app=$!
result=0
wait -n -p stopped "$app" "$cache" || result=$?
if [[ "$stopped" == "$cache" ]]; then
  echo 'Redis stopped. Shutting down the operator.' >&2
  exit 1
fi
exit "$result"
