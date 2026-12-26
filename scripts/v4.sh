#!/usr/bin/env bash
set -euo pipefail
export RF_LOCAL_INSTANCE=demo-v4 RF_LOCAL_SCRIPT=scripts/v4.sh
export RF_LOCAL_PORT=20868 RF_LOCAL_BROKER_PORT=20869 RF_LOCAL_PGPORT=55489 RF_LOCAL_REDIS_PORT=16789
exec "$(dirname "$0")/local.sh" "$@"
