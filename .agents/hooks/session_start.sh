#!/usr/bin/env bash
set -euo pipefail

# Consume stdin payload from Antigravity hook runner and emit valid SessionStart protojson.
cat >/dev/null || true

cat <<'EOF'
{
  "injectSteps": [
    {
      "systemMessage": {
        "systemMessage": "WaveMap 3D Agent Harness active. Read AGENTS.md, activate workspace skills in .agents/skills/ (build-wavemap, verify-wavemap, extend-wavemap, deploy-ubuntu), and run ./harness/run.sh all to validate changes (Rust preferred over Go, zero external deps, zero Swift, zero em dashes)."
      }
    }
  ]
}
EOF
