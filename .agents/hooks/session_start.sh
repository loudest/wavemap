#!/usr/bin/env bash
set -euo pipefail

# Consume stdin payload from Antigravity hook runner and emit valid SessionStart protojson.
cat >/dev/null || true

cat <<'EOF'
{
  "injectSteps": [
    {
      "systemMessage": {
        "systemMessage": "WaveMap Agent Harness active. Read AGENTS.md, activate workspace skills in .agents/skills/ (build-wavemap, verify-wavemap, extend-wavemap, security-audit-wavemap, deploy-ubuntu), and run ./harness/run.sh all to validate changes (Rust preferred over Go, zero external deps, zero Swift, strict dual-backend parity, loopback security defaults, zero em dashes)."
      }
    }
  ]
}
EOF
