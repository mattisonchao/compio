#!/usr/bin/env bash
# run.sh <base binary> <rule binary> <rounds> <out file>: every version of a scenario right after the other, in an order that shifts each round
set -euo pipefail
base=$1 rule=$2 rounds=$3 out=$4
# `default-again` is `default` once more: what differs between the two is the noise of the machine
versions=(default interval-250us interval-1ms rule yield_now default-again)
scenarios="echo-200us:8 echo-5ms:15 file-200us:8 file-5ms:15 burst-200us:8 burst-5ms:12 many-200us:8 many-1ms:10 messages:3 empty-1:2 empty-32:2 work-10us:2"
: > "$out"
for ((r = 0; r < rounds; r++)); do
  for s in $scenarios; do
    for ((i = 0; i < ${#versions[@]}; i++)); do
      v=${versions[$(((i + r) % ${#versions[@]}))]}
      bin=$base; [ "$v" = rule ] && bin=$rule
      timeout 180 "$bin" "${s%:*}" "$v" "${s#*:}" | sed "s/^/$r /" >> "$out"
    done
  done
  echo "round $r over, $(date -u +%T), load $(cut -d' ' -f1-3 /proc/loadavg)"
done
