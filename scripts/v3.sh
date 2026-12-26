#!/usr/bin/env bash
set -euo pipefail
export RF_LOCAL_INSTANCE=demo-v3 RF_LOCAL_SCRIPT=scripts/v3.sh
export RF_LOCAL_PORT=18868 RF_LOCAL_BROKER_PORT=18869 RF_LOCAL_PGPORT=55459 RF_LOCAL_REDIS_PORT=16489
exec "$(dirname "$0")/local.sh" "$@"
