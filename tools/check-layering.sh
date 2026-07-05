#!/usr/bin/env bash
#
# Enforce the app/ui/model layering boundary documented in
# src/doc/plan-08-layering-assessment.md (§7 Guardrail).
#
#   ui/    = rendering only        -> no HTTP client, DB, raw sockets, DICOM file parsing
#   model/ = domain data + compute -> no egui widget APIs (Color32/ColorImage tolerated)
#
# Exits 0 when clean, 1 (with a report) on any violation. Pure grep, no deps.
# Run from anywhere in the repo:  bash tools/check-layering.sh

set -uo pipefail
cd "$(git rev-parse --show-toplevel)" || exit 2

fail=0

# check <description> <extended-regex> <dir>
check() {
  local desc="$1" regex="$2" dir="$3" hits
  hits="$(grep -rnE --include='*.rs' -- "$regex" "$dir" 2>/dev/null || true)"
  if [ -n "$hits" ]; then
    printf '✗ %s\n' "$desc"
    printf '%s\n' "$hits" | sed 's/^/      /'
    fail=1
  fi
}

# ── ui/ must stay rendering-only ────────────────────────────────────────────
# (A self-owned listener socket via tiny_http is the one accepted exception and
#  is not matched here — it is not an HTTP *client*.)
check "ui/ contains networking/DB/file-parsing — move it to backend" \
  'reqwest|rusqlite|std::net|dicom_object::open_file|dicom_open_file' \
  src/ui

# ui/ dialogs must go through the dispatcher, not per-backend echo
check "ui/ calls a per-backend echo directly — use backend::echo_connection" \
  'backend::(dimse|dicomweb|fhir|filesystem)::echo' \
  src/ui

# ── model/ must be egui-widget-free (value types Color32/ColorImage are fine) ─
check "model/ uses egui widget APIs — rendering belongs in ui" \
  'egui::(Ui|Window|Response|Context|Painter)\b|ui:[[:space:]]*&mut' \
  src/model

if [ "$fail" -ne 0 ]; then
  echo
  echo "Layering violations found. See src/doc/plan-08-layering-assessment.md §7."
  exit 1
fi

echo "✓ layering checks passed"
