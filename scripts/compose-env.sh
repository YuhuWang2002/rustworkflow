#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
touch .env
for key in POSTGRES_PASSWORD RUSTFLOW_DB_PASSWORD N8N_API_KEY N8N_ENCRYPTION_KEY RUSTFLOW_WEBHOOK_KEY QUEUE_BULL_REDIS_PASSWORD RUNNER_TOKEN_1 RUNNER_TOKEN_2; do
  if ! grep -q "^${key}=" .env; then
    secret=$(openssl rand -hex 32)
    printf '%s=%s\n' "$key" "$secret" >> .env
  fi
done
echo "Prepared .env without replacing existing keys. Back up this file securely."
