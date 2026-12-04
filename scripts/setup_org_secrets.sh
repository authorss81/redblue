#!/usr/bin/env bash
# Securely uploads and distributes OpenCode API keys slot-by-slot across all
# ecosystem organizations and personal Wave 1 ops repos (`OPENCODE_KEY_1` across all
# targets first, then `OPENCODE_KEY_2`, etc.).

set -euo pipefail

KEY_FILE="${1:-keys.txt}"
if [ ! -f "$KEY_FILE" ] && [ -f "$HOME/Desktop/keys.txt" ]; then
    KEY_FILE="$HOME/Desktop/keys.txt"
fi

ORGS=(
    "rb-pkg-sys"
    "rb-pkg-web"
    "rb-pkg-net"
    "rb-pkg-data"
    "rb-pkg-math"
    "rb-pkg-ai"
    "rb-pkg-crypto"
    "rb-pkg-media"
    "rb-pkg-cli"
    "rb-apps-org"
    "rb-lean"
)
REPOS=(
    "authorss81/rbos-ops"
)

echo "=========================================================="
echo " Redblue Ecosystem OpenCode Key Provisioner (Slot-by-Slot)"
echo "=========================================================="

if ! command -v gh &> /dev/null; then
    echo "Error: GitHub CLI ('gh') is not installed. Please install from https://cli.github.com"
    exit 1
fi

if ! gh auth status &> /dev/null; then
    echo "Error: GitHub CLI is not logged in. Please run 'gh auth login' first."
    exit 1
fi

if [ ! -f "$KEY_FILE" ]; then
    echo "Error: Key file '$KEY_FILE' not found! Save keys one per line in keys.txt (on Desktop or pass path)."
    exit 1
fi

mapfile -t KEYS < <(tr -d '\r' < "$KEY_FILE" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//' | grep -v '^#' | grep -v '^$' || true)
TOTAL_KEYS=${#KEYS[@]}

if [ "$TOTAL_KEYS" -eq 0 ]; then
    echo "Error: Key file '$KEY_FILE' contains 0 valid keys."
    exit 1
fi

TARGETS=()
KINDS=()
for org in "${ORGS[@]}"; do TARGETS+=("$org"); KINDS+=("org"); done
for repo in "${REPOS[@]}"; do TARGETS+=("$repo"); KINDS+=("repo"); done
TOTAL_TARGETS=${#TARGETS[@]}

declare -A ASSIGNED SUCCEEDED FAILED
for t in "${TARGETS[@]}"; do
    ASSIGNED[$t]=0
    SUCCEEDED[$t]=0
    FAILED[$t]=0
done

echo "[OK] Loaded $TOTAL_KEYS API key(s) from '$KEY_FILE'."
echo "[OK] Provisioning across $TOTAL_TARGETS targets (slot 1 for all, then slot 2, ...)."
echo "----------------------------------------------------------"

SUCCESS_COUNT=0
FAIL_COUNT=0

for i in "${!KEYS[@]}"; do
    KEY="${KEYS[$i]}"
    IDX=$((i % TOTAL_TARGETS))
    TARGET="${TARGETS[$IDX]}"
    KIND="${KINDS[$IDX]}"
    SLOT=$(( (i / TOTAL_TARGETS) + 1 ))
    [ "$SLOT" -gt 20 ] && break
    SECRET_NAME="OPENCODE_KEY_${SLOT}"

    ASSIGNED[$TARGET]=$((ASSIGNED[$TARGET] + 1))
    echo -n "Setting $SECRET_NAME on $TARGET [$KIND]... "

    if [ "$KIND" = "org" ]; then
        ok_cmd=(gh secret set "$SECRET_NAME" --org "$TARGET" --visibility all)
    else
        ok_cmd=(gh secret set "$SECRET_NAME" --repo "$TARGET")
    fi

    if printf '%s' "$KEY" | "${ok_cmd[@]}" &> /dev/null; then
        echo "[OK]"
        SUCCEEDED[$TARGET]=$((SUCCEEDED[$TARGET] + 1))
        SUCCESS_COUNT=$((SUCCESS_COUNT + 1))
    else
        echo "[FAILED]"
        FAILED[$TARGET]=$((FAILED[$TARGET] + 1))
        FAIL_COUNT=$((FAIL_COUNT + 1))
    fi
done

echo ""
echo "=========================================================="
echo " Per-Repo / Per-Org Key Assignment Summary"
echo "=========================================================="
for i in "${!TARGETS[@]}"; do
    t="${TARGETS[$i]}"
    k="${KINDS[$i]}"
    printf "  %-24s | %-4s | assigned: %2d | ok: %2d | failed: %2d\n" \
        "$t" "$k" "${ASSIGNED[$t]}" "${SUCCEEDED[$t]}" "${FAILED[$t]}"
done
echo "----------------------------------------------------------"
echo " Total keys loaded: $TOTAL_KEYS | Succeeded: $SUCCESS_COUNT | Failed: $FAIL_COUNT"
echo "=========================================================="
