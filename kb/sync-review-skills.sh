#!/bin/sh
set -eu

DRY_RUN=""
case "${1:-}" in
  "")
    ;;
  --dry-run)
    DRY_RUN="--dry-run"
    ;;
  *)
    printf 'usage: %s [--dry-run]\n' "$0" >&2
    exit 2
    ;;
esac

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
AGENTS_SKILLS="${AGENTS_SKILLS:-$HOME/.agents/skills}"
KB_SKILLS="$REPO_ROOT/kb/skills"
XCODE_SKILLS="$AGENTS_SKILLS/xcode-skills"
OVERLAY_DIR="$REPO_ROOT/kb/overlays"

delete_obsolete() {
  name="$1"
  if [ -n "$DRY_RUN" ]; then
    printf '[dry-run] delete obsolete skill if present: %s\n' "$name"
    return 0
  fi
  if output=$(krakozhia skills delete "$name" 2>&1); then
    printf '%s\n' "$output"
    return 0
  fi
  case "$output" in
    *"not found"*|*"NotFound"*)
      printf 'obsolete skill already absent: %s\n' "$name"
      ;;
    *)
      printf '%s\n' "$output" >&2
      return 1
      ;;
  esac
}

sync_skill() {
  from_dir="$1"
  name="$2"
  shift 2
  printf 'syncing %s\n' "$name"
  if [ -n "$DRY_RUN" ]; then
    krakozhia skills sync --from "$from_dir" --only "$name" --enabled=true "$@" --dry-run
  else
    krakozhia skills sync --from "$from_dir" --only "$name" --enabled=true "$@"
  fi
}

delete_obsolete "m10-performance"
delete_obsolete "unsafe-checker"

# Personal rules from kb/skills/
sync_skill "$KB_SKILLS" "go-rules" --languages go --path-pattern '' --lens codex,correctness-security,standards-simplification,tests-verification
sync_skill "$KB_SKILLS" "rust-c-rules" --languages c,cpp,rust --path-pattern '' --lens codex,correctness-security,standards-simplification,tests-verification,performance-systems
sync_skill "$KB_SKILLS" "swift-rules" --languages swift --path-pattern '**/*.swift,**/*.xcconfig,**/*.pbxproj' --lens codex,correctness-security,standards-simplification,tests-verification
sync_skill "$KB_SKILLS" "python-rules" --languages python --path-pattern '' --lens codex,correctness-security,standards-simplification
sync_skill "$KB_SKILLS" "docs-and-pr-rules" --languages '' --path-pattern '**/*.md,**/*.mdx,**/*.svg,.github/**,**/*.sh,**/Makefile' --lens codex,standards-simplification,infra-ops
sync_skill "$KB_SKILLS" "rapira-rules" --project rapira --languages '' --path-pattern '' --lens codex,correctness-security,standards-simplification,tests-verification,performance-systems
sync_skill "$KB_SKILLS" "roadrunner-rules" --project roadrunner --languages '' --path-pattern '' --lens codex,correctness-security,standards-simplification,tests-verification
sync_skill "$KB_SKILLS" "redlamp-rules" --project redlamp --languages '' --path-pattern '' --lens codex,standards-simplification

# Curated domain skills from ~/.agents/skills/
sync_skill "$AGENTS_SKILLS" "code-security" --languages '' --path-pattern '' --lens codex,correctness-security
sync_skill "$AGENTS_SKILLS" "use-modern-go" --languages go --path-pattern '**/*.go' --lens codex,correctness-security,standards-simplification,tests-verification
sync_skill "$AGENTS_SKILLS" "rust-best-practices" --languages rust --path-pattern '**/*.rs' --lens codex,correctness-security,standards-simplification,tests-verification
sync_skill "$AGENTS_SKILLS" "rust-async-patterns" --languages rust --path-pattern '**/*.rs' --lens codex,correctness-security,standards-simplification
sync_skill "$AGENTS_SKILLS" "rust-ffi" --languages c,rust --path-pattern '**/*.c,**/*.h,**/*.rs,**/build.rs' --lens codex,correctness-security,standards-simplification
sync_skill "$AGENTS_SKILLS" "rust-profiling" --languages rust --path-pattern '**/*.rs,**/benches/**,**/Cargo.toml' --lens codex,performance-systems
sync_skill "$AGENTS_SKILLS" "cpu-cache-opt" --languages c,cpp,rust --path-pattern '**/*.c,**/*.h,**/*.cc,**/*.cpp,**/*.rs' --lens codex,performance-systems
sync_skill "$AGENTS_SKILLS" "postgres-best-practices" --languages go,rust,sql --path-pattern '**/*.sql,**/migrations/**,**/store/**' --lens codex,correctness-security,performance-systems,standards-simplification
sync_skill "$AGENTS_SKILLS" "temporal-developer" --languages go,rust,yaml --path-pattern '**/*temporal*,**/*workflow*,**/reviewwf/**,**/temporal/**' --lens codex,correctness-security,standards-simplification
sync_skill "$AGENTS_SKILLS" "temporal-observability" --languages go,rust,yaml --path-pattern '**/*temporal*,**/*workflow*,**/reviewwf/**,**/temporal/**' --lens codex,infra-ops,standards-simplification
sync_skill "$AGENTS_SKILLS" "swiftui-pro" --languages swift --path-pattern '**/*.swift' --lens codex,standards-simplification
sync_skill "$AGENTS_SKILLS" "swift-concurrency-pro" --languages swift --path-pattern '**/*.swift' --lens codex,correctness-security,standards-simplification
sync_skill "$AGENTS_SKILLS" "swiftdata-pro" --languages swift --path-pattern '**/*.swift' --lens codex,correctness-security,standards-simplification
sync_skill "$AGENTS_SKILLS" "swift-testing-pro" --languages swift --path-pattern '**/*Tests.swift,**/Tests/**/*.swift' --lens codex,tests-verification --overlay "$OVERLAY_DIR/swift-testing-pro.md"
sync_skill "$AGENTS_SKILLS" "github-actions-efficiency" --languages yaml --path-pattern '.github/workflows/**' --lens codex,infra-ops
sync_skill "$AGENTS_SKILLS" "github-actions-hardening" --languages yaml --path-pattern '.github/workflows/**' --lens codex,correctness-security,infra-ops
sync_skill "$AGENTS_SKILLS" "gitops-workflow" --languages yaml --path-pattern '**/argocd*.yaml,**/kustomization.yaml,k8s/**' --lens codex,infra-ops
sync_skill "$AGENTS_SKILLS" "helm-chart-scaffolding" --languages yaml --path-pattern '**/Chart.yaml,**/templates/**,**/values*.yaml,helm/**' --lens codex,infra-ops
sync_skill "$AGENTS_SKILLS" "kubernetes-skill" --languages yaml --path-pattern '**/deployment*.yaml,**/service*.yaml,**/statefulset*.yaml,deploy/k8s/**,k8s/**' --lens codex,correctness-security,infra-ops
sync_skill "$AGENTS_SKILLS" "promql" --languages yaml --path-pattern '**/*alert*,**/*grafana*,**/*metrics*,**/*prometheus*,**/*rule*.yaml' --lens codex,infra-ops
sync_skill "$AGENTS_SKILLS" "siderolabs" --languages yaml --path-pattern '**/*omni*,**/*talos*,**/talconfig*,**/talos/**' --lens codex,infra-ops

# Core Xcode skills from ~/.agents/skills/xcode-skills/
sync_skill "$XCODE_SKILLS" "swiftui-specialist" --languages swift --path-pattern '**/*.swift' --lens codex,standards-simplification,performance-systems
sync_skill "$XCODE_SKILLS" "swiftui-whats-new-27" --languages swift --path-pattern '**/*.swift' --lens codex,standards-simplification
sync_skill "$XCODE_SKILLS" "app-resizability" --languages swift --path-pattern '**/*.swift' --lens codex,standards-simplification
sync_skill "$XCODE_SKILLS" "modernize-tests" --languages swift --path-pattern '**/*Tests.swift,**/Tests/**/*.swift' --lens codex,tests-verification
sync_skill "$XCODE_SKILLS" "audit-xcode-security-settings" --languages swift,c,cpp --path-pattern '**/*.xcconfig,**/*.pbxproj,**/*.swift' --lens codex,correctness-security
sync_skill "$XCODE_SKILLS" "xctrace" --languages swift --path-pattern '**/*.swift' --lens codex,performance-systems
