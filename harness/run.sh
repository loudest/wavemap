#!/usr/bin/env bash
set -euo pipefail

# WaveMap 3D Agent Verification Harness
# Usage:
#   ./harness/run.sh preflight [--json]
#   ./harness/run.sh lint [--json]
#   ./harness/run.sh test [--json]
#   ./harness/run.sh build [--json]
#   ./harness/run.sh smoke [--json]
#   ./harness/run.sh all [--json]

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CMD="${1:-all}"
shift || true

JSON_MODE=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --json)
      JSON_MODE=1
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

RESULTS=()
OVERALL_OK=1

record_stage() {
  local name="$1"
  local status="$2"
  local detail="$3"
  RESULTS+=("${name}|${status}|${detail}")
  if [[ "$status" != "PASS" && "$status" != "SKIP" ]]; then
    OVERALL_OK=0
  fi
  if [[ "$JSON_MODE" -eq 0 ]]; then
    printf '[%-4s] %-10s %s\n' "$status" "$name" "$detail"
  fi
}

run_preflight() {
  local os_name arch_name has_rust has_go has_git selected
  os_name="$(uname -s)"
  arch_name="$(uname -m)"
  has_rust=0
  has_go=0
  has_git=0
  command -v cargo >/dev/null 2>&1 && command -v rustc >/dev/null 2>&1 && has_rust=1
  command -v go >/dev/null 2>&1 && has_go=1
  command -v git >/dev/null 2>&1 && has_git=1

  if [[ "$has_rust" -eq 1 ]]; then
    selected="rust"
  elif [[ "$has_go" -eq 1 ]]; then
    selected="go"
  else
    record_stage "preflight" "FAIL" "Neither Rust nor Go toolchain found in PATH"
    return 1
  fi

  local detail="os=${os_name}/${arch_name} selected=${selected} rust=${has_rust} go=${has_go} git=${has_git}"
  record_stage "preflight" "PASS" "$detail"
}

run_lint() {
  local issues=()

  # 1. Zero Swift files allowed
  if find "$ROOT_DIR" -maxdepth 4 -name '*.swift' -not -path '*/target/*' | grep -q .; then
    issues+=("swift files detected (Swift is prohibited)")
  fi

  # 2. Zero external Rust crates in rust/Cargo.toml
  if [[ -f "$ROOT_DIR/rust/Cargo.toml" ]]; then
    if awk '/^\[dependencies\]/{flag=1;next}/^\[/{flag=0}flag && /^[[:space:]]*[A-Za-z0-9_-]+[[:space:]]*=/{found=1}END{exit !found}' "$ROOT_DIR/rust/Cargo.toml"; then
      issues+=("external crates found in rust/Cargo.toml")
    fi
  else
    issues+=("missing rust/Cargo.toml")
  fi

  # 3. Zero external Go modules in go.mod
  if [[ -f "$ROOT_DIR/go.mod" ]]; then
    if grep -Eq '^[[:space:]]*require[[:space:]]' "$ROOT_DIR/go.mod"; then
      issues+=("external Go modules found in go.mod")
    fi
  else
    issues+=("missing go.mod")
  fi

  # 4 & 5. Validate zero em dashes (U+2014), .agents/hooks.json, and SKILL.md frontmatter
  if command -v python3 >/dev/null 2>&1; then
    if ! python3 - "$ROOT_DIR" <<'PY'
import json, os, re, sys

root = sys.argv[1]
em_dash = "\u2014"
check_paths = [
    "AGENTS.md", "README.md", "Makefile", "cmd", "internal",
    "rust/src", "rust/Cargo.toml", "docs", "deploy", "scripts", "harness", ".agents",
]
em_hits = []
for rel in check_paths:
    full = os.path.join(root, rel)
    if os.path.isfile(full):
        files = [full]
    elif os.path.isdir(full):
        files = []
        for dp, _, fns in os.walk(full):
            for fn in fns:
                files.append(os.path.join(dp, fn))
    else:
        continue
    for fp in files:
        try:
            txt = open(fp, "r", encoding="utf-8").read()
        except Exception:
            continue
        if em_dash in txt:
            em_hits.append(os.path.relpath(fp, root))
if em_hits:
    sys.stderr.write("em dash found in: " + ", ".join(sorted(em_hits)) + "\n")
    sys.exit(1)

hooks_path = os.path.join(root, ".agents", "hooks.json")
with open(hooks_path, "r", encoding="utf-8") as f:
    hooks = json.load(f)
assert isinstance(hooks, dict) and len(hooks) > 0, "hooks.json must be non-empty object"

skills_dir = os.path.join(root, ".agents", "skills")
skill_files = []
for entry in sorted(os.listdir(skills_dir)):
    p = os.path.join(skills_dir, entry, "SKILL.md")
    if os.path.isfile(p):
        skill_files.append(p)
        text = open(p, "r", encoding="utf-8").read()
        assert text.startswith("---\n"), f"{p} missing YAML frontmatter"
        fm = text.split("---\n", 2)[1]
        assert "name:" in fm and "description:" in fm, f"{p} missing name/description"
assert len(skill_files) >= 1, "at least one skill required"

# Validate relative markdown links in README.md and docs/*.md
link_re = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
md_files = [os.path.join(root, "README.md")]
docs_dir = os.path.join(root, "docs")
if os.path.isdir(docs_dir):
    for fn in sorted(os.listdir(docs_dir)):
        if fn.endswith(".md"):
            md_files.append(os.path.join(docs_dir, fn))
broken_links = []
for fp in md_files:
    if not os.path.isfile(fp):
        continue
    txt = open(fp, "r", encoding="utf-8").read()
    for target in link_re.findall(txt):
        if target.startswith(("http://", "https://", "mailto:", "#")):
            continue
        clean = target.split("#", 1)[0]
        if not clean:
            continue
        resolved = os.path.normpath(os.path.join(os.path.dirname(fp), clean))
        if not os.path.exists(resolved):
            broken_links.append(f"{os.path.relpath(fp, root)} -> {target}")
if broken_links:
    sys.stderr.write("broken markdown links: " + ", ".join(broken_links) + "\n")
    sys.exit(1)
PY
    then
      issues+=("em dash check, markdown links, or .agents/hooks.json / SKILL.md validation failed")
    fi
  else
    EM_BYTES="$(printf '\342\200\224')"
    if grep -rn "$EM_BYTES" \
      "$ROOT_DIR/AGENTS.md" \
      "$ROOT_DIR/README.md" \
      "$ROOT_DIR/Makefile" \
      "$ROOT_DIR/cmd" \
      "$ROOT_DIR/internal" \
      "$ROOT_DIR/rust/src" \
      "$ROOT_DIR/rust/Cargo.toml" \
      "$ROOT_DIR/docs" \
      "$ROOT_DIR/deploy" \
      "$ROOT_DIR/scripts" \
      "$ROOT_DIR/harness" \
      "$ROOT_DIR/.agents" >/dev/null 2>&1; then
      issues+=("em dash (U+2014) found in repository files")
    fi
  fi

  # 6. Validate JS syntax when node is present and runnable in this environment
  if command -v node >/dev/null 2>&1 && command -v python3 >/dev/null 2>&1; then
    if ! python3 - "$ROOT_DIR/internal/server/web/app.js" "$ROOT_DIR/internal/server/web/llm-worker.js" <<'PY'
import subprocess, sys
probe = subprocess.run(["node", "-e", "process.exit(0)"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
if probe.returncode != 0:
    sys.exit(0)  # Node cannot start in restricted sandbox; skip optional JS check
for js_path in sys.argv[1:]:
    chk = subprocess.run(["node", "--check", js_path], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if chk.returncode != 0:
        sys.exit(chk.returncode)
PY
    then
      issues+=("JavaScript syntax error in internal/server/web/*.js")
    fi
  fi

  if [[ ${#issues[@]} -gt 0 ]]; then
    local joined
    joined="$(IFS='; '; echo "${issues[*]}")"
    record_stage "lint" "FAIL" "$joined"
    return 1
  fi

  record_stage "lint" "PASS" "zero-deps, zero-swift, zero-em-dash, valid docs links, skills & hooks"
}

run_tests() {
  local ran=0
  local detail=""

  if command -v cargo >/dev/null 2>&1 && command -v rustc >/dev/null 2>&1; then
    if [[ "$JSON_MODE" -eq 0 ]]; then
      if ! cargo test --manifest-path "$ROOT_DIR/rust/Cargo.toml"; then
        record_stage "test" "FAIL" "rust tests failed"
        return 1
      fi
    else
      if ! cargo test --manifest-path "$ROOT_DIR/rust/Cargo.toml" >/dev/null 2>&1; then
        record_stage "test" "FAIL" "rust tests failed"
        return 1
      fi
    fi
    ran=$((ran + 1))
    detail="rust:ok"
  fi

  if command -v go >/dev/null 2>&1; then
    if [[ "$JSON_MODE" -eq 0 ]]; then
      if ! (cd "$ROOT_DIR" && go vet ./... && go test -race ./...); then
        record_stage "test" "FAIL" "go vet or race tests failed"
        return 1
      fi
    else
      if ! (cd "$ROOT_DIR" && go vet ./... >/dev/null 2>&1 && go test -race ./... >/dev/null 2>&1); then
        record_stage "test" "FAIL" "go vet or race tests failed"
        return 1
      fi
    fi
    ran=$((ran + 1))
    detail="${detail:+${detail} }go-vet+race:ok"
  fi

  if [[ "$ran" -eq 0 ]]; then
    record_stage "test" "FAIL" "no Rust or Go toolchain available to run tests"
    return 1
  fi

  record_stage "test" "PASS" "$detail"
}

run_build() {
  if [[ "$JSON_MODE" -eq 0 ]]; then
    if ! "$ROOT_DIR/scripts/build.sh" || ! "$ROOT_DIR/scripts/build.sh" --linux; then
      record_stage "build" "FAIL" "backend release or linux build failed"
      return 1
    fi
  else
    if ! "$ROOT_DIR/scripts/build.sh" >/dev/null 2>&1 || ! "$ROOT_DIR/scripts/build.sh" --linux >/dev/null 2>&1; then
      record_stage "build" "FAIL" "backend release or linux build failed"
      return 1
    fi
  fi

  if [[ ! -x "$ROOT_DIR/dist/wavemap" ]]; then
    record_stage "build" "FAIL" "dist/wavemap binary missing after build"
    return 1
  fi

  local size_h
  size_h="$(ls -lh "$ROOT_DIR/dist/wavemap" | awk '{print $5}')"
  record_stage "build" "PASS" "dist/wavemap (${size_h}) + linux targets ready"
}

run_smoke() {
  if [[ ! -x "$ROOT_DIR/dist/wavemap" ]]; then
    record_stage "smoke" "FAIL" "dist/wavemap not built; run build first"
    return 1
  fi
  if [[ "$JSON_MODE" -eq 0 ]]; then
    if "$ROOT_DIR/harness/smoke_test.sh" "$ROOT_DIR/dist/wavemap"; then
      record_stage "smoke" "PASS" "health, SSE, mesh-off router, target persistence, 1-60m trails, security probes verified"
    else
      record_stage "smoke" "FAIL" "live API/SSE smoke verification failed"
      return 1
    fi
  else
    if "$ROOT_DIR/harness/smoke_test.sh" "$ROOT_DIR/dist/wavemap" >/dev/null 2>&1; then
      record_stage "smoke" "PASS" "health, SSE, mesh-off router, target persistence, 1-60m trails, security probes verified"
    else
      record_stage "smoke" "FAIL" "live API/SSE smoke verification failed"
      return 1
    fi
  fi
}

emit_json() {
  python3 - "$OVERALL_OK" "${RESULTS[@]}" <<'PY'
import json, sys
overall = sys.argv[1] == "1"
stages = []
for item in sys.argv[2:]:
    name, status, detail = item.split("|", 2)
    stages.append({"stage": name, "status": status, "detail": detail})
print(json.dumps({"ok": overall, "stages": stages}, indent=2))
PY
}

case "$CMD" in
  preflight)
    run_preflight || true
    ;;
  lint)
    run_lint || true
    ;;
  test)
    run_tests || true
    ;;
  build)
    run_build || true
    ;;
  smoke)
    run_smoke || true
    ;;
  all)
    run_preflight && run_lint && run_tests && run_build && run_smoke || true
    ;;
  *)
    echo "Usage: $0 {preflight|lint|test|build|smoke|all} [--json]" >&2
    exit 2
    ;;
esac

if [[ "$JSON_MODE" -eq 1 ]]; then
  emit_json
fi

if [[ "$OVERALL_OK" -ne 1 ]]; then
  exit 1
fi
