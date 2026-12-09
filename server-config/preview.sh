# =============================================================================
# Preview deployment lifecycle manager
# Deploys GitHub PR branches into nspawn containers as running web apps.
#
# Each repo self-describes its deployment via a preview-config.nix at its root.
# tekton fetches that file, builds a NixOS container closure from it, and runs
# the container.  No repo-specific knowledge lives in this script.
# =============================================================================

AGENT_DIR="/var/lib/claude-agents"
PREVIEW_DIR="/var/lib/preview-deploys"
CADDY_DIR="/etc/caddy/previews"
FLAKE_DIR="/etc/nixos"
SECRETS_FILE="/var/secrets/preview.env"
SUBNET_PREFIX="10.100"
CONFIG_CACHE_DIR="$PREVIEW_DIR/.config-cache"
CLOSURE_CACHE_DIR="$PREVIEW_DIR/.closure-cache"
# Root-only bare mirrors of preview repos (see "Code sync" below)
REPO_CACHE_DIR="$PREVIEW_DIR/.repo-cache"
CONTAINERS_DIR="/var/lib/nixos-containers"
# Sleeping previews (see "Sleep and wake" below). A file named after the slug
# in SLEEP_DIR marks it asleep; the mtime of its file in ACTIVITY_DIR is its
# last create, update or wake. Caddy writes each preview host's access log to
# CADDY_LOG_DIR/<slug>@<host>.log ('@' can't appear in a slug).
SLEEP_DIR="$PREVIEW_DIR/.sleep"
ACTIVITY_DIR="$PREVIEW_DIR/.activity"
CADDY_LOG_DIR="/var/log/caddy/previews"

# -- Load secrets -------------------------------------------------------------
load_secrets() {
    if [[ -f "$SECRETS_FILE" ]]; then
        # A leftover PAT would override the caller's token; refuse instead.
        if grep -q '^[[:space:]]*\(export[[:space:]]\+\)\?GITHUB_TOKEN=' "$SECRETS_FILE"; then
            fatal "$SECRETS_FILE still sets GITHUB_TOKEN. PAT auth has been removed: delete that line and revoke the PAT (see docs/deployment-guide.md)."
        fi
        set -a
        # shellcheck source=/dev/null
        source "$SECRETS_FILE"
        set +a
    fi
}

# -- Helpers ------------------------------------------------------------------
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m'

info()    { echo -e "${CYAN}[INFO]${NC} $*"; }
success() { echo -e "${GREEN}[OK]${NC} $*"; }
warn()    { echo -e "${YELLOW}[WARN]${NC} $*"; }
error()   { echo -e "${RED}[ERROR]${NC} $*" >&2; }
fatal()   { error "$@"; exit 1; }

ensure_root() {
    if [[ $EUID -ne 0 ]]; then
        fatal "This command must be run as root."
    fi
}

ensure_dirs() {
    mkdir -p "$PREVIEW_DIR" "$CADDY_DIR" "$AGENT_DIR" "$CONFIG_CACHE_DIR" "$CLOSURE_CACHE_DIR" "$REPO_CACHE_DIR" \
        "$SLEEP_DIR" "$ACTIVITY_DIR"
    chmod 700 "$REPO_CACHE_DIR"
    # Caddy refuses a config whose log file it can't open, so it must own this.
    install -d -m 0750 -o caddy -g caddy "$CADDY_LOG_DIR"
}

# -- IP allocation (shared with agents) --------------------------------------
# Slots are recycled: we scan tracking files to find used slots, then pick
# the lowest available one.  Uses a /16 subnet (10.100.0.0–10.100.255.255).
# Uses flock for atomic claim to prevent concurrent creates from being
# assigned the same slot.

MAX_SLOT=32512
SLOT_LOCK="$AGENT_DIR/.slot.lock"

used_slots() {
    local dir file slot
    for dir in "$AGENT_DIR" "$PREVIEW_DIR"; do
        [[ -d "$dir" ]] || continue
        for file in "$dir"/*; do
            [[ -f "$file" ]] || continue
            local name
            name=$(basename "$file")
            [[ "$name" == .* ]] && continue
            [[ "$name" == *.type ]] && continue
            [[ "$name" == *.meta ]] && continue
            [[ "$name" == *.sha ]] && continue
            slot=$(awk '{print $1}' "$file")
            [[ "$slot" =~ ^[0-9]+$ ]] && echo "$slot"
        done
    done
}

next_slot() {
    local -A in_use
    local s
    while read -r s; do
        in_use[$s]=1
    done < <(used_slots)

    local slot
    for (( slot=1; slot<=MAX_SLOT; slot++ )); do
        if [[ -z "${in_use[$slot]:-}" ]]; then
            echo "$slot"
            return
        fi
    done
    fatal "No free IP slots available (all $MAX_SLOT slots in use)."
}

claim_slot() {
    local tracking_file="$1"
    shift
    local extra_fields="$*"
    (
        flock 9
        local slot
        slot=$(next_slot)
        read -r host_ip local_ip <<< "$(slot_to_ips "$slot")"
        if [[ -n "$extra_fields" ]]; then
            echo "${slot} ${host_ip} ${local_ip} ${extra_fields}" > "$tracking_file"
        else
            echo "${slot} ${host_ip} ${local_ip}" > "$tracking_file"
        fi
        echo "$slot"
    ) 9>"$SLOT_LOCK"
}

slot_to_ips() {
    local slot="$1"
    local host_flat=$(( slot * 2 ))
    local local_flat=$(( slot * 2 + 1 ))
    local host_third=$(( host_flat / 256 ))
    local host_fourth=$(( host_flat % 256 ))
    local local_third=$(( local_flat / 256 ))
    local local_fourth=$(( local_flat % 256 ))
    echo "${SUBNET_PREFIX}.${host_third}.${host_fourth}" "${SUBNET_PREFIX}.${local_third}.${local_fourth}"
}

# -- PostgreSQL helpers -------------------------------------------------------

generate_password() {
    head -c 32 /dev/urandom | base64 | tr -dc 'a-zA-Z0-9' | head -c 24
}

create_db() {
    local slug="$1"
    local db_name="preview_${slug//-/_}"
    local db_user="preview_${slug//-/_}"
    local db_pass
    db_pass=$(generate_password)

    info "Creating PostgreSQL database '$db_name'..." >&2

    sudo -u postgres psql -c "CREATE USER ${db_user} WITH PASSWORD '${db_pass}';" &>/dev/null || \
        sudo -u postgres psql -c "ALTER USER ${db_user} WITH PASSWORD '${db_pass}';" &>/dev/null
    sudo -u postgres psql -c "CREATE DATABASE ${db_name} OWNER ${db_user};" &>/dev/null || true

    echo "$db_pass"
}

drop_db() {
    local slug="$1"
    local db_name="preview_${slug//-/_}"
    local db_user="preview_${slug//-/_}"

    info "Dropping PostgreSQL database '$db_name'..."
    sudo -u postgres psql -c "DROP DATABASE IF EXISTS ${db_name};"
    sudo -u postgres psql -c "DROP USER IF EXISTS ${db_user};"
}

# -- GitHub helpers -----------------------------------------------------------

valid_repo() {
    local repo="$1" part
    [[ "$repo" =~ ^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$ && "$repo" != *.git ]] || return 1
    for part in "${repo%%/*}" "${repo#*/}"; do
        [[ "$part" != .* ]] || return 1
    done
}

# Branch names go into git refspecs, the space-separated tracking file and
# single-quoted values in /etc/preview.env. Accept any name git does (so
# `fix(ui)/header` or non-ASCII names work), except the quoting and shell
# characters a repo's own setup script might trip over.
valid_branch() {
    local branch="$1"
    # What git forbids in a ref (~ ^ : ? * [ \), then ' " ` $ ; & | < >.
    local bad="~^:?*[\\'\"\`\$;&|<>"
    [[ -n "$branch" ]] || return 1
    [[ "$branch" != *[[:cntrl:][:space:]]* ]] || return 1
    [[ "$branch" != *["$bad"]* ]] || return 1
    case "$branch" in
        [-/.]*|*/|*.|*.lock|*..*|*//*|*@\{*) return 1 ;;
    esac
}

validate_repo_branch() {
    valid_repo "$1" || fatal "Invalid repo name '$1' (expected owner/repo)."
    valid_branch "$2" || fatal "Invalid branch name '$2'."
}

plain_repo_url() {
    echo "https://github.com/$1.git"
}

# Prints a GitHub token that can read <repo>: a contents:read GitHub App
# installation token scoped to <repo>, from the preview webhook, with at least
# min_ttl seconds left. It is only ever used on the host.
# Args: repo [min_ttl_seconds]
get_github_token() {
    local repo="$1" min_ttl="${2:-}"
    local webhook_port="${WEBHOOK_PORT:-3100}"
    local -a query=(--data-urlencode "repo=${repo}")
    if [[ -n "$min_ttl" ]]; then
        query+=(--data-urlencode "min_ttl=${min_ttl}")
    fi
    local response http_code body
    response=$(curl -s -G -w '\n%{http_code}' "${query[@]}" \
        "http://127.0.0.1:${webhook_port}/internal/token" 2>/dev/null) || response=$'\n000'
    http_code="${response##*$'\n'}"
    body="${response%$'\n'*}"
    if [[ "$http_code" == "200" ]]; then
        local expires_at
        expires_at=$(jq -r '.expires_at' <<< "$body")
        info "Using GitHub App token for ${repo} (expires ${expires_at})" >&2
        jq -r '.token' <<< "$body"
        return
    fi
    local reason
    reason=$(jq -r '.error // empty' <<< "$body" 2>/dev/null || true)
    fatal "Could not get a GitHub App token for ${repo} from the preview webhook (HTTP ${http_code}${reason:+: $reason}). Check 'systemctl status preview-webhook' and the GITHUB_APP_* settings in $SECRETS_FILE."
}

get_commit_sha() {
    local repo="$1" branch="$2" token="$3"
    # URL-encode the branch name so slashes (e.g. feature/foo) don't break the API path
    local encoded_branch
    encoded_branch=$(printf '%s' "$branch" | jq -sRr @uri)
    local sha http_code body
    body=$(curl -s -w '\n%{http_code}' \
        -H "Authorization: Bearer ${token}" \
        -H "Accept: application/vnd.github+json" \
        "https://api.github.com/repos/${repo}/commits/${encoded_branch}")
    http_code=$(echo "$body" | tail -1)
    body=$(echo "$body" | sed '$d')
    sha=$(echo "$body" | jq -r '.sha')
    if [[ -z "$sha" ]] || [[ "$sha" == "null" ]]; then
        local api_msg
        api_msg=$(echo "$body" | jq -r '.message // empty' 2>/dev/null)
        fatal "Could not get commit SHA for ${repo}@${branch} (HTTP ${http_code}${api_msg:+: $api_msg})"
    fi
    echo "$sha"
}

# Fetches preview-config.nix from GitHub, cached by commit SHA.
get_or_fetch_config() {
    local repo="$1" branch="$2" commit_sha="$3" token="$4"
    local cached_config="$CONFIG_CACHE_DIR/${commit_sha}.nix"

    if [[ -f "$cached_config" ]]; then
        info "Using cached config (${commit_sha:0:8})" >&2
        echo "$cached_config"
        return
    fi

    info "Fetching preview-config.nix from ${repo}@${branch} (${commit_sha:0:8})..." >&2
    if ! curl -sf \
        -H "Authorization: Bearer ${token}" \
        "https://raw.githubusercontent.com/${repo}/${commit_sha}/preview-config.nix" \
        -o "$cached_config"; then
        rm -f "$cached_config"
        fatal "preview-config.nix not found in ${repo}@${branch}. Add it to your repo root."
    fi

    echo "$cached_config"
}

# -- Per-preview lock ---------------------------------------------------------

valid_slug() {
    [[ "$1" =~ ^[a-z0-9]+(-[a-z0-9]+)*$ ]]
}

# A preview's .meta comes from the repo's preview-config.nix, which is
# untrusted (see "Untrusted configs" in docs/preview-deployments.md), so its
# values are checked before they reach a host-side command, URL or Caddy file.
valid_port() {
    [[ "$1" =~ ^[0-9]{1,5}$ ]] && [[ $((10#$1)) -ge 1 && $((10#$1)) -le 65535 ]]
}

# DNS labels joined by dots, e.g. "admin" or "app.landing".
valid_host_prefix() {
    [[ "$1" =~ ^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$ ]]
}

valid_route_path() {
    [[ "$1" =~ ^/[A-Za-z0-9._~/*-]*$ ]]
}

valid_unit_name() {
    [[ "$1" =~ ^[A-Za-z0-9][A-Za-z0-9_.@:-]*$ ]]
}

# Serialises create/update/destroy of one preview. The dashboard and the
# webhook can run them at once, and the code sync that finishes last would
# otherwise win even with an older commit. Held until the script exits, on fd
# 7, which every command that enters a container closes (a process left
# inside could otherwise hold the lock forever).
# With "nowait", returns 1 instead of waiting when the lock is taken.
# Args: slug [nowait]
lock_slug() {
    local slug="$1" mode="${2:-}"
    valid_slug "$slug" || fatal "Invalid preview slug '$slug'."
    [[ "${LOCKED_SLUG:-}" == "$slug" ]] && return 0
    mkdir -p "$PREVIEW_DIR/.locks"
    exec 7>"$PREVIEW_DIR/.locks/${slug}.lock"
    if ! flock -n 7; then
        [[ "$mode" == nowait ]] && return 1
        info "Waiting for another operation on preview '$slug' to finish..." >&2
        flock 7
    fi
    LOCKED_SLUG="$slug"
}

# -- Container access ---------------------------------------------------------

# nixos-container run with an empty environment. Its `su` stays in the
# container's PID namespace while the command runs, so whatever this script
# inherited (the dashboard's or webhook's secrets) would be readable there.
# Args: slug -- cmd...
nc_run() {
    env -i PATH="$PATH" nixos-container run "$@" 7>&-
}

# Absolute /nix/store path of a host binary. Containers share the host's
# /nix/store, so the path works inside them whatever the repo's config installs.
store_bin() {
    local bin
    bin=$(command -v "$1") || { error "'$1' not found on the host."; return 1; }
    [[ "$bin" == /nix/store/* ]] || bin=$(readlink -f "$bin")
    if [[ "$bin" != /nix/store/* ]]; then
        error "'$1' does not resolve into /nix/store (got '$bin')."
        return 1
    fi
    echo "$bin"
}

# Runs a bash script as `preview` inside a running container, in /home/preview
# with host git and coreutils on PATH. stdin is passed through. Killed after
# `seconds` so a wedged container can't hang the caller.
# Args: seconds slug script script-args...
run_as_preview() {
    local seconds="$1" slug="$2" script="$3"
    shift 3
    local bash_bin runuser_bin git_bin cat_bin tool_path
    bash_bin=$(store_bin bash) || return 1
    runuser_bin=$(store_bin runuser) || return 1
    git_bin=$(store_bin git) || return 1
    cat_bin=$(store_bin cat) || return 1
    tool_path="$(dirname "$git_bin"):$(dirname "$cat_bin")"
    check_machine_leader "$slug" || return 1
    timeout "$seconds" env -i PATH="$PATH" nixos-container run "$slug" -- \
        "$runuser_bin" -u preview -- \
        "$bash_bin" -c "export PATH='${tool_path}' HOME=/home/preview; cd /home/preview; ${script}" \
        preview-sync "$@" 7>&-
}

# `nixos-container start` can return before activation has created the
# preview user and its home.
wait_for_preview_user() {
    local slug="$1" i
    for i in {1..30}; do
        # A stale registration doesn't clear itself, so don't wait it out.
        check_machine_leader "$slug" || return 1
        # Fails until `preview` exists (runuser) and has a home (cd).
        run_as_preview 30 "$slug" true </dev/null &>/dev/null && return 0
        sleep 1
    done
    error "User 'preview' or its home /home/preview doesn't exist in '$slug' (preview-config.nix must define them)."
    return 1
}

# -- Code sync ----------------------------------------------------------------
# Tekton never hands a GitHub credential to a preview container. (The repo's
# preview-config.nix is still evaluated as root with --impure, so a malicious
# config can read host files during the build; that needs the build sandboxed
# and is tracked in #204.) The host fetches each
# branch into a root-only bare mirror with the GitHub App token, which reaches
# git as an HTTP header through GIT_CONFIG_* env vars (never argv, a URL or a
# file). It then streams a git bundle over stdin into a bare repo in the
# container owned by `preview` (~/.tekton-src.git). A git insteadOf rule there
# points the repo's GitHub URL at that bare repo, so the setup service clones
# and fetches PREVIEW_REPO_URL as before and gets the host's commits.
#
# The host never writes this into the container's rootfs, so a symlink planted
# inside the container can't redirect a root write on the host.

mirror_path() {
    echo "$REPO_CACHE_DIR/${1%%/*}/${1#*/}.git"
}

# The mirror ref that tracks <branch>. Branch names are hex-encoded into one
# flat name: under refs/heads/, a previewed (later deleted) `feature` would
# block `feature/x` from ever being fetched.
mirror_branch_ref() {
    echo "refs/tekton-branch/$(printf '%s' "$1" | od -An -tx1 | tr -d ' \n')"
}

# Drops <branch>'s mirror ref once no preview of <repo> tracks it, so the
# mirror doesn't keep deleted branches' history forever. Best effort.
# Args: repo branch
mirror_forget_branch() {
    local repo="$1" branch="$2" mirror slug _slot _host_ip _local_ip r b
    mirror=$(mirror_path "$repo")
    [[ -f "$mirror/HEAD" ]] || return 0
    while IFS= read -r slug; do
        read -r _slot _host_ip _local_ip r b 2>/dev/null < "$PREVIEW_DIR/$slug" || continue
        [[ "$r" == "$repo" && "$b" == "$branch" ]] && return 0
    done < <(list_slugs)
    (
        flock 8 || exit 1
        git --git-dir "$mirror" update-ref -d "$(mirror_branch_ref "$branch")"
    ) 8>"${mirror}.lock" 2>/dev/null || true
}

# Runs host git with the token as an HTTP header for this one process.
# Args: token git-args...
git_with_token() {
    local token="$1" basic
    shift
    basic=$(printf 'x-access-token:%s' "$token" | base64 -w0)
    GIT_TERMINAL_PROMPT=0 \
        GIT_HTTP_LOW_SPEED_LIMIT=1000 \
        GIT_HTTP_LOW_SPEED_TIME=60 \
        GIT_CONFIG_COUNT=1 \
        GIT_CONFIG_KEY_0=http.https://github.com/.extraHeader \
        GIT_CONFIG_VALUE_0="Authorization: Basic ${basic}" \
        timeout 600 git "$@"
}

# Fetches <branch> into the repo's mirror and makes sure <commit_sha> is in it.
# Args: repo branch commit_sha token
mirror_fetch() {
    local repo="$1" branch="$2" commit_sha="$3" token="$4"
    [[ "$commit_sha" =~ ^[0-9a-f]{40}$ ]] || fatal "Invalid commit id '$commit_sha'."
    local mirror url ref
    mirror=$(mirror_path "$repo")
    url=$(plain_repo_url "$repo")
    ref=$(mirror_branch_ref "$branch")
    mkdir -p "$(dirname "$mirror")"

    info "Fetching ${repo}@${branch} into the host mirror..." >&2
    # Each step checks its status: errexit is off when a caller tests this.
    (
        flock 8 || exit 1
        [[ -f "$mirror/HEAD" ]] || git init --quiet --bare "$mirror" || exit 1
        git_with_token "$token" --git-dir "$mirror" fetch --quiet --no-tags -- \
            "$url" "+refs/heads/${branch}:${ref}" || exit 1
        if ! git --git-dir "$mirror" cat-file -e "${commit_sha}^{commit}" 2>/dev/null; then
            # Force-pushed away since we read the branch head: fetch it by id.
            git_with_token "$token" --git-dir "$mirror" fetch --quiet --no-tags -- \
                "$url" "$commit_sha" || exit 1
        fi
    ) 8>"${mirror}.lock" || fatal "Could not fetch ${repo}@${branch} (${commit_sha:0:8}) on the host."
}

# Writes a bundle of <commit_sha> (as <ref>) from the mirror. With base_sha,
# the bundle only holds what base_sha lacks, and fails if base_sha isn't an
# ancestor of commit_sha.
# Args: mirror ref commit_sha bundle [base_sha]
make_bundle() {
    local mirror="$1" ref="$2" commit_sha="$3" bundle="$4" base_sha="${5:-}"
    local -a revs=("$ref")
    (
        flock 8 || exit 1
        if [[ -n "$base_sha" ]]; then
            git --git-dir "$mirror" merge-base --is-ancestor "$base_sha" "$commit_sha" 2>/dev/null || exit 1
            revs+=("^${base_sha}")
        fi
        git --git-dir "$mirror" update-ref "$ref" "$commit_sha" || exit 1
        rc=0
        git --git-dir "$mirror" bundle create --quiet "$bundle" "${revs[@]}" || rc=1
        git --git-dir "$mirror" update-ref -d "$ref" || true
        exit "$rc"
    ) 8>"${mirror}.lock"
}

# Runs inside the container as `preview`, with the bundle on stdin.
# Args: branch commit bundle-ref url url-with-empty-token
# shellcheck disable=SC2016  # expanded by the container-side bash, not here
CONTAINER_SYNC_SCRIPT='
set -euo pipefail
branch=$1 commit=$2 ref=$3 url=$4 empty_token_url=$5
src=$HOME/.tekton-src.git
[ -f "$src/HEAD" ] || git init --quiet --bare "$src"
bundle=$(mktemp "$HOME/.tekton-bundle.XXXXXX")
trap '\''rm -f "$bundle"'\'' EXIT
cat > "$bundle"
# Fails when the bundle is incremental and its base commit is missing here.
git -C "$src" bundle verify --quiet "$bundle" >/dev/null 2>&1
git -C "$src" fetch --quiet --no-tags "$bundle" "+$ref:refs/heads/$branch"
[ "$(git -C "$src" rev-parse "refs/heads/$branch")" = "$commit" ]
git -C "$src" symbolic-ref HEAD "refs/heads/$branch"
# Clones and fetches of the repo read from $src. The second URL is what
# configs written for /etc/preview-token build now that the file is gone.
git config --global --unset-all "url.$src.insteadOf" || true
git config --global --add "url.$src.insteadOf" "$url"
git config --global --add "url.$src.insteadOf" "$empty_token_url"
# Previews from older tekton versions kept a token in the app remote.
if [ -d app/.git ] && git -C app remote get-url origin >/dev/null 2>&1; then
    git -C app remote set-url origin "$url"
fi
echo "Preview code is at ${commit:0:8}."
'

# Puts <commit_sha> of <branch> into the container's ~/.tekton-src.git, where
# the setup service clones or fetches it from. The container must be running
# and mirror_fetch must have brought the commit in. With base_sha (the commit
# the container already has), sends only the new objects, falling back to the
# full history if that fails.
# Runs in a subshell so the EXIT trap removes the host bundle on any failure.
# Args: slug repo branch commit_sha [base_sha]
sync_code() (
    local slug="$1" repo="$2" branch="$3" commit_sha="$4" base_sha="${5:-}"
    local mirror url empty_token_url bundle ref
    mirror=$(mirror_path "$repo")
    url=$(plain_repo_url "$repo")
    empty_token_url="https://x-access-token:@github.com/${repo}.git"
    ref="refs/tekton-preview/${slug}"
    bundle=$(mktemp "$REPO_CACHE_DIR/.bundle.XXXXXX")
    trap 'rm -f "$bundle"' EXIT

    wait_for_preview_user "$slug" || exit 1

    info "Syncing ${commit_sha:0:8} into preview '$slug'..."
    if [[ -n "$base_sha" && "$base_sha" != "$commit_sha" ]]; then
        if make_bundle "$mirror" "$ref" "$commit_sha" "$bundle" "$base_sha" &&
            run_as_preview 600 "$slug" "$CONTAINER_SYNC_SCRIPT" \
                "$branch" "$commit_sha" "$ref" "$url" "$empty_token_url" < "$bundle"; then
            exit 0
        fi
        warn "Incremental sync into '$slug' failed; sending the full history."
    fi
    make_bundle "$mirror" "$ref" "$commit_sha" "$bundle" || {
        error "Could not bundle ${repo}@${commit_sha:0:8} from the host mirror."
        exit 1
    }
    run_as_preview 600 "$slug" "$CONTAINER_SYNC_SCRIPT" \
        "$branch" "$commit_sha" "$ref" "$url" "$empty_token_url" < "$bundle" || {
        error "Could not sync code into preview '$slug'."
        exit 1
    }
)

# -- Token scrub --------------------------------------------------------------
# Previews created by older tekton versions hold a GitHub token in
# /etc/preview-token and in the app's git remote URL.

# Resolves a path under a container root, following symlinks, and fails if it
# doesn't exist or resolves outside the root.
# Args: root relative-path
resolve_in_root() {
    local root="$1" rel="$2" resolved
    resolved=$(realpath -e -P -- "$root/$rel" 2>/dev/null) || return 1
    if [[ "$resolved" != "$root"/* ]]; then
        warn "Refusing ${root}/${rel}: it resolves to ${resolved}, outside the container root." >&2
        return 1
    fi
    echo "$resolved"
}

# Args: slug repo
# Called in conditionals, so it checks every step instead of relying on errexit.
scrub_preview() {
    local slug="$1" repo="$2"
    local containers root
    containers=$(realpath -e -P -- "$CONTAINERS_DIR" 2>/dev/null) || return 0
    root=$(realpath -e -P -- "$containers/$slug" 2>/dev/null) || return 0
    if [[ "$root" != "$containers/"* ]]; then
        warn "Refusing to scrub '$slug': its root resolves to ${root}." >&2
        return 1
    fi
    if ! valid_repo "$repo"; then
        warn "Can't scrub '$slug': invalid repo '$repo'." >&2
        return 1
    fi
    local url
    url=$(plain_repo_url "$repo")

    # Decide from the unit itself: `nixos-container status` says "down" while
    # the container is still starting (or auto-restarting), and its own
    # services already run then. Only a unit that is fully inactive or failed
    # takes the host-side path; anything in between is unknown.
    local state
    state=$(timeout 30 systemctl show -p ActiveState --value "container@${slug}" </dev/null 2>/dev/null) || state=""
    case "$state" in
        active)
            # A running container could swap a path between a host-side check
            # and the write, so the container cleans up after itself.
            check_machine_leader "$slug" || return 1
            timeout 120 env -i PATH="$PATH" nixos-container run "$slug" -- \
                rm -f /etc/preview-token </dev/null 7>&- || return 1
            # shellcheck disable=SC2016  # expanded by the container-side bash
            run_as_preview 120 "$slug" '
                [ -e app/.git ] || exit 0
                git -C app remote get-url origin >/dev/null 2>&1 || exit 0
                git -C app remote set-url origin "$1"' \
                "$url" </dev/null || return 1
            ;;
        inactive|failed)
            # rm doesn't follow a symlink in the last component; the directory
            # is resolved and checked first.
            local etc_dir git_config current
            if etc_dir=$(resolve_in_root "$root" etc); then
                rm -f -- "$etc_dir/preview-token" || return 1
            fi
            [[ -e "$root/home/preview/app/.git" || -L "$root/home/preview/app/.git" ]] || return 0
            git_config=$(resolve_in_root "$root" home/preview/app/.git/config) || return 1
            # A FIFO or device planted there would hang or misdirect git.
            if [[ ! -f "$git_config" ]]; then
                warn "Skipping git remote scrub for '$slug': ${git_config} isn't a regular file." >&2
                return 1
            fi
            current=$(timeout 30 git config --file "$git_config" --get remote.origin.url 2>/dev/null || true)
            if [[ -n "$current" && "$current" != "$url" ]]; then
                # --file runs no hooks and reads no other config.
                timeout 30 git config --file "$git_config" remote.origin.url "$url" || return 1
            fi
            ;;
        *)
            warn "Can't scrub '$slug': its container is ${state:-in an unknown state}; try again once it's up or stopped." >&2
            return 1
            ;;
    esac
}

# -- Nix closure building -----------------------------------------------------

# A repo's preview-config.nix is untrusted: an agent can write it. Restricted
# evaluation alone isn't enough, because getFlake "path:/some/dir" still copies
# any directory the evaluator can read into the world-readable store. So
# evaluation also runs as a throwaway user with an empty environment, no
# network, and a root directory holding only the store and the daemon socket
# (an allowlist, so no host file is readable). Builds run in
# nix-daemon's sandbox; fixed-output builds share the host network, so the
# tekton-nixbld firewall chain keeps them off loopback (where /internal
# endpoints trust the caller) and private addresses.

# The flake reference of the nixpkgs pinned in FLAKE_DIR's flake.lock, as a
# locked store path: the same nixpkgs (and so the same closures) as before, and
# readable in restricted mode. rev and lastModified feed the NixOS version label.
# It reads flake.lock directly: `nix flake archive` or `metadata` would copy all
# of FLAKE_DIR (configuration.nix included) into the world-readable store.
locked_nixpkgs_ref() {
    local lock="${FLAKE_DIR}/flake.lock" path locked ref
    path=$(nix eval --raw --impure --expr "
        let lock = builtins.fromJSON (builtins.readFile ${lock});
            node = lock.nodes.\${lock.nodes.\${lock.root}.inputs.nixpkgs};
        in (builtins.fetchTree node.locked).outPath") || return 1
    locked=$(jq -er '.nodes[.nodes[.root].inputs.nixpkgs].locked
        | "lastModified=\(.lastModified)&rev=\(.rev)&narHash=\(.narHash | @uri)"' "$lock") || return 1
    ref="path:${path}?${locked}"
    # It is interpolated into a Nix string.
    [[ "$ref" =~ ^path:/nix/store/[a-z0-9]+-source\?lastModified=[0-9]+\&rev=[0-9a-f]{40}\&narHash=[A-Za-z0-9%._-]+$ ]] ||
        return 1
    echo "$ref"
}

require_build_firewall() {
    # A host with no IPv6 address anywhere (not even ::1) has no IPv6 traffic
    # to filter, and nixbld-firewall.nix adds no IPv6 rules when
    # networking.enableIPv6 is off.
    local ipt ipts=(iptables)
    if [[ -s /proc/net/if_inet6 ]]; then ipts+=(ip6tables); fi
    for ipt in "${ipts[@]}"; do
        { "$ipt" -w -C OUTPUT -m owner --gid-owner nixbld -j tekton-nixbld &&
            "$ipt" -w -C tekton-nixbld -o lo -j REJECT; } 2>/dev/null ||
            fatal "The tekton-nixbld firewall chain is missing (${ipt}), so a repo's preview-config.nix could reach local services from a Nix build. /etc/nixos/configuration.nix must import ./nixbld-firewall.nix (docs/deployment-guide.md, \"Upgrading an existing server\")."
    done
    # Every rule, not just the jump: keep in sync with nixbld-firewall.nix.
    local rule
    for rule in "-o lo" "-d 10.0.0.0/8" "-d 172.16.0.0/12" "-d 192.168.0.0/16" "-d 100.64.0.0/10" "-d 169.254.0.0/16"; do
        # shellcheck disable=SC2086 # the rule is a list of iptables arguments
        iptables -w -C tekton-nixbld $rule -j REJECT 2>/dev/null ||
            fatal "The tekton-nixbld firewall chain lacks its '${rule}' rule. Run nixos-rebuild switch."
    done
    if [[ ${#ipts[@]} -eq 2 ]]; then
        for rule in "-o lo" "-d fc00::/7" "-d fe80::/10" "-d 64:ff9b::/96" "-d 64:ff9b:1::/48"; do
            # shellcheck disable=SC2086
            ip6tables -w -C tekton-nixbld $rule -j REJECT 2>/dev/null ||
                fatal "The tekton-nixbld firewall chain lacks its IPv6 '${rule}' rule. Run nixos-rebuild switch."
        done
    fi
    # The chain matches builds by the nixbld group, so builds must run as
    # nixbld users, sandboxed, with no unsandboxed fallback.
    [[ "$(nix config show build-users-group 2>/dev/null)" == nixbld ]] ||
        fatal "Nix's build-users-group isn't nixbld, so the tekton-nixbld firewall chain doesn't apply to Nix builds."
    [[ "$(nix config show auto-allocate-uids 2>/dev/null || echo false)" == false ]] ||
        fatal "Nix's auto-allocate-uids is on, so Nix builds don't run in the nixbld group and the tekton-nixbld firewall chain doesn't apply to them. Turn it off."
    [[ "$(nix config show sandbox 2>/dev/null)" == true && "$(nix config show sandbox-fallback 2>/dev/null)" == false ]] ||
        fatal "Nix must run builds sandboxed with no fallback (sandbox = true, sandbox-fallback = false; set by nixbld-firewall.nix)."
}

# Runs `nix build` on an expression that imports <preview-config>.
# Call it in the background (`&`): it sets traps, which must be that subshell's own.
untrusted_nix_build() {
    local config_store="$1" expr="$2" nix_bin unit root rc=0
    nix_bin=$(readlink -f "$(command -v nix)") || return 1
    # Names the unit and its runtime directory. Unique, because both builds
    # run at once.
    unit="tekton-preview-eval-${BASHPID}-${RANDOM}"
    # Nix needs a HOME the user owns for its cache, or it falls back to the
    # read-only /. A per-run runtime directory is owned by the throwaway user,
    # and is deleted with the unit, so one config can't poison the next run's
    # caches.
    # An empty root directory: inside it the evaluator sees only the paths
    # bound below, not even the host's /etc/nix, so the features it needs are
    # passed on the command line. (TemporaryFileSystem=/ is silently ignored,
    # so it can't do this.)
    root=$(mktemp -d /run/tekton-preview-root.XXXXXX) || return 1
    chmod 0755 "$root"
    # The build is a systemd unit of its own, so killing `preview` doesn't
    # stop it: stop it here. Only empty mount points are left in the root
    # directory, since the mounts lived in the unit's namespace.
    # After a normal finish --collect has already removed the unit, so the
    # stop fails (5, not loaded); under errexit that would end the trap early
    # and become the exit status. Cleanup must never change the result.
    trap '{ systemctl stop "${unit}.service" 2>/dev/null; rm -rf --one-file-system "$root"; } || true' EXIT
    trap 'exit 143' TERM INT HUP
    systemd-run --quiet --pipe --wait --collect "--unit=${unit}" \
        --property=DynamicUser=yes \
        "--property=RootDirectory=${root}" \
        --property=MountAPIVFS=yes \
        "--property=BindReadOnlyPaths=/nix/store /nix/var/nix/daemon-socket" \
        --property=PrivateTmp=yes \
        --property=PrivateDevices=yes \
        --property=ProtectSystem=strict \
        --property=ProtectHome=yes \
        --property=ProtectProc=invisible \
        --property=ProtectKernelTunables=yes \
        --property=ProtectKernelModules=yes \
        --property=ProtectControlGroups=yes \
        --property=NoNewPrivileges=yes \
        --property=IPAddressDeny=any \
        --property=RestrictAddressFamilies=AF_UNIX \
        --property=MemoryMax=6G \
        --property=TasksMax=512 \
        --property=RuntimeMaxSec=3600 \
        "--property=RuntimeDirectory=${unit}" \
        "--setenv=HOME=/run/${unit}" \
        --setenv=NIX_REMOTE=daemon \
        "$nix_bin" build --impure --no-link --print-out-paths \
            --extra-experimental-features "nix-command flakes" \
            --option restrict-eval true \
            --option allowed-uris "" \
            -I "preview-config=${config_store}" \
            --expr "$expr" < /dev/null &
    # In the background, so a signal runs the traps without waiting for it.
    wait $! || rc=$?
    return "$rc"
}

# Builds toplevel + previewMeta for a repo's preview-config.nix.
# Results are cached by commit SHA.  Both builds run in parallel.
build_preview_closure() {
    local config_file="$1" commit_sha="$2" admin_ssh_key="$3"

    # Validate SSH key doesn't contain characters that would break the Nix string literal
    if [[ "$admin_ssh_key" =~ [\$\`\\] ]]; then
        fatal "ADMIN_SSH_KEY contains unsafe characters (\$, \`, \\). Check $SECRETS_FILE."
    fi

    local toplevel_cache="$CLOSURE_CACHE_DIR/${commit_sha}.toplevel"
    local meta_cache="$CLOSURE_CACHE_DIR/${commit_sha}.meta-path"

    local need_toplevel=1 need_meta=1
    if [[ -f "$toplevel_cache" ]] && [[ -d "$(cat "$toplevel_cache" 2>/dev/null)" ]]; then
        info "Using cached closure (${commit_sha:0:8})" >&2
        need_toplevel=0
    fi
    if [[ -f "$meta_cache" ]] && [[ -f "$(cat "$meta_cache" 2>/dev/null)" ]]; then
        need_meta=0
    fi
    if [[ $need_toplevel -eq 0 ]] && [[ $need_meta -eq 0 ]]; then
        return
    fi

    require_build_firewall

    # Trusted inputs are resolved here, as root; the untrusted evaluation only
    # gets store paths.
    local nixpkgs_ref config_store
    nixpkgs_ref=$(locked_nixpkgs_ref) || fatal "Could not resolve nixpkgs from ${FLAKE_DIR}/flake.lock."
    config_store=$(nix-store --add "$config_file") || fatal "Could not add ${config_file} to the store."

    # Both builds share the same nix expression structure; only the last `in` clause differs.
    # Use a heredoc so variable expansion is clean and the nix strings are unambiguous.
    local nix_modules
    nix_modules=$(cat <<NIXEOF
let
  nixpkgs  = builtins.getFlake "${nixpkgs_ref}";
  pkgs     = import nixpkgs { system = "x86_64-linux"; config.allowUnfree = true; };
  nixosCfg = nixpkgs.lib.nixosSystem {
    system  = "x86_64-linux";
    modules = [
      { nixpkgs.pkgs = pkgs; }
      (import <preview-config>)
      { users.users.root.openssh.authorizedKeys.keys = [ "${admin_ssh_key}" ]; }
    ];
  };
in
NIXEOF
)

    # Run both nix builds in parallel; track PIDs so we can check individual exit codes
    local toplevel_out meta_out
    local toplevel_tmp meta_tmp toplevel_err meta_err
    toplevel_tmp=$(mktemp)
    meta_tmp=$(mktemp)
    toplevel_err=$(mktemp)
    meta_err=$(mktemp)
    local toplevel_pid=-1 meta_pid=-1

    if [[ $need_toplevel -eq 1 ]]; then
        info "Building container closure (${commit_sha:0:8})..." >&2
        untrusted_nix_build "$config_store" \
            "${nix_modules} nixosCfg.config.system.build.toplevel" \
            > "$toplevel_tmp" 2>"$toplevel_err" &
        toplevel_pid=$!
    fi

    if [[ $need_meta -eq 1 ]]; then
        untrusted_nix_build "$config_store" \
            "${nix_modules} nixosCfg.config.system.build.previewMeta" \
            > "$meta_tmp" 2>"$meta_err" &
        meta_pid=$!
    fi

    # Pass a signal on to the builds, so they stop their units, and wait for that.
    # shellcheck disable=SC2046 # one pid per word
    trap 'kill $(jobs -p) 2>/dev/null; wait; exit 143' TERM INT HUP
    local toplevel_rc=0 meta_rc=0
    if [[ $toplevel_pid -ne -1 ]]; then
        wait "$toplevel_pid" || toplevel_rc=$?
    fi
    if [[ $meta_pid -ne -1 ]]; then
        wait "$meta_pid" || meta_rc=$?
    fi
    trap - TERM INT HUP

    if [[ $need_toplevel -eq 1 ]] && [[ $toplevel_rc -ne 0 || ! -s "$toplevel_tmp" ]]; then
        cat "$toplevel_err" >&2
        rm -f "$toplevel_tmp" "$meta_tmp" "$toplevel_err" "$meta_err"
        fatal "nix build failed for toplevel (${commit_sha:0:8})"
    fi

    if [[ $need_meta -eq 1 ]] && [[ $meta_rc -ne 0 || ! -s "$meta_tmp" ]]; then
        cat "$meta_err" >&2
        rm -f "$toplevel_tmp" "$meta_tmp" "$toplevel_err" "$meta_err"
        fatal "nix build failed for previewMeta (${commit_sha:0:8})"
    fi

    if [[ $need_toplevel -eq 1 ]]; then
        toplevel_out=$(cat "$toplevel_tmp")
        echo "$toplevel_out" > "$toplevel_cache"
        success "Container closure built: ${toplevel_out}" >&2
    fi

    if [[ $need_meta -eq 1 ]]; then
        meta_out=$(cat "$meta_tmp")
        echo "$meta_out" > "$meta_cache"
    fi

    rm -f "$toplevel_tmp" "$meta_tmp" "$toplevel_err" "$meta_err"
}

# -- Caddy route management ---------------------------------------------------

# Writes Caddy config blocks for a route array from the meta JSON.
# Routes are sorted by path length descending (most specific first, "/" last).
# A reverse_proxy to the container, indented for a handle block. A Caddy
# reload closes every proxied WebSocket and stream unless stream_close_delay
# is set, and every preview's sleep or wake reloads Caddy for all of them, so
# an open LiveView or SSE on one preview would drop whenever another one
# slept. With the delay, a stream survives reloads for up to that long.
# Args: upstream
generate_caddy_proxy() {
    echo "        reverse_proxy $1 {"
    echo "            stream_close_delay 1h"
    echo "        }"
}

generate_caddy_route_blocks() {
    local container_ip="$1"
    local meta_file="$2"
    local routes_sel="$3"

    while IFS= read -r route; do
        local path port strip_prefix
        path=$(echo "$route" | jq -r '.path')
        port=$(echo "$route" | jq -r '.port')
        strip_prefix=$(echo "$route" | jq -r '.stripPrefix // false')
        # This writes into a Caddy file, so warnings go to stderr.
        if ! valid_route_path "$path" || ! valid_port "$port"; then
            warn "Skipping a route with an invalid path or port in ${meta_file}: ${route:0:100}" >&2
            continue
        fi

        if [[ "$path" == "/" ]]; then
            # Catch-all: wrapped in handle { } so it participates in Caddy's
            # mutual-exclusivity group with the other handle blocks above it.
            echo "    handle {"
            generate_caddy_proxy "${container_ip}:${port}"
            echo "    }"
        elif [[ "$strip_prefix" == "true" ]]; then
            # Strip-prefix routing (e.g. /admin/*): redir bare path + handle_path
            local base_path="${path%/\*}"
            echo "    redir ${base_path} ${base_path}/"
            echo "    handle_path ${path} {"
            generate_caddy_proxy "${container_ip}:${port}"
            echo "    }"
        else
            echo "    handle ${path} {"
            generate_caddy_proxy "${container_ip}:${port}"
            echo "    }"
        fi
    done < <(jq -c "${routes_sel} | sort_by([(.path | length), .path]) | reverse | .[]" "$meta_file")
}

# The access log `preview sleep-idle` reads a host's last request from.
# Args: slug host
generate_caddy_log_block() {
    local slug="$1" host="$2"
    echo "    log {"
    echo "        output file ${CADDY_LOG_DIR}/${slug}@${host}.log {"
    echo "            roll_size 1MiB"
    echo "            roll_keep 1"
    echo "        }"
    echo "    }"
}

# A sleeping preview's routes: everything goes to the waker in preview-webhook,
# which starts `preview wake` and serves a "waking up" page meanwhile.
generate_caddy_wake_block() {
    local slug="$1"
    echo "    reverse_proxy 127.0.0.1:${WAKE_PORT:-3101} {"
    echo "        header_up X-Preview-Slug ${slug}"
    echo "    }"
}

# Routes to the container, or to the waker while the preview is asleep.
# Sleep and wake pass "asleep"/"awake" to write the routes before changing the
# sleep mark, so the mark never disagrees with what Caddy is serving.
# Args: slug container_ip domain meta_file [awake|asleep]
write_caddy_config() {
    local slug="$1"
    local container_ip="$2"
    local domain="$3"
    local meta_file="$4"
    local state="${5:-}"

    local asleep=0
    case "$state" in
        asleep) asleep=1 ;;
        awake) ;;
        *) is_asleep "$slug" && asleep=1 ;;
    esac

    {
        echo "${slug}.${domain} {"
        echo "    import cloudflare_tls"
        generate_caddy_log_block "$slug" "${slug}.${domain}"
        if [[ $asleep -eq 1 ]]; then
            generate_caddy_wake_block "$slug"
        else
            generate_caddy_route_blocks "$container_ip" "$meta_file" ".routes"
        fi
        echo "}"

        # Extra host blocks (e.g. landing subdomains)
        local n_extra
        n_extra=$(jq '.extraHosts | length' "$meta_file")
        for ((i=0; i<n_extra; i++)); do
            local prefix
            prefix=$(jq -r ".extraHosts[${i}].prefix" "$meta_file")
            # It becomes a hostname and a log file name.
            if ! valid_host_prefix "$prefix"; then
                warn "Skipping extra host with invalid prefix '${prefix:0:64}' in ${meta_file}." >&2
                continue
            fi
            echo ""
            echo "${prefix}-${slug}.${domain} {"
            echo "    import cloudflare_tls"
            generate_caddy_log_block "$slug" "${prefix}-${slug}.${domain}"
            if [[ $asleep -eq 1 ]]; then
                generate_caddy_wake_block "$slug"
            else
                generate_caddy_route_blocks "$container_ip" "$meta_file" ".extraHosts[${i}].routes"
            fi
            echo "}"
        done
    } > "${CADDY_DIR}/${slug}.caddy"

    systemctl reload caddy
}

remove_caddy_config() {
    local slug="$1"
    rm -f "${CADDY_DIR}/${slug}.caddy"
    systemctl reload caddy
}

# -- Secret generation helpers ------------------------------------------------

generate_secret_hex() {
    local length="${1:-64}"
    head -c $(( length / 2 + 1 )) /dev/urandom | od -An -tx1 | tr -d ' \n' | head -c "$length"
}

generate_secret_base64() {
    local bytes="${1:-32}"
    head -c "$bytes" /dev/urandom | base64 | tr -d '\n'
}

# -- Container environment helpers --------------------------------------------

# Writes /etc/preview.env into the container root. Runs right after
# `nixos-container create`, before the container first boots.
# Args: slug repo branch domain host_ip db_mode db_pass meta_file
write_env_files() {
    local slug="$1" repo="$2" branch="$3" domain="$4" host_ip="$5"
    local db_mode="$6" db_pass="$7" meta_file="$8"

    local container_root="${CONTAINERS_DIR}/${slug}"
    mkdir -p "${container_root}/etc"

    local preview_host="${slug}.${domain}"
    local preview_url="https://${preview_host}"

    local db_name="preview_${slug//-/_}"
    local db_user="preview_${slug//-/_}"

    # /etc/preview.env — readable by preview user (644); no GitHub credential.
    local env_file="${container_root}/etc/preview.env"
    {
        echo "PREVIEW_REPO_URL='https://github.com/${repo}.git'"
        echo "PREVIEW_BRANCH='${branch}'"
        echo "PREVIEW_HOST='${preview_host}'"
        echo "PREVIEW_URL='${preview_url}'"

        if [[ "$db_mode" == "host" ]]; then
            echo "DATABASE_URL='postgresql://${db_user}:${db_pass}@${host_ip}:5432/${db_name}'"
        fi

        # Forward host secrets declared by the repo's preview-config.nix
        local n_secrets
        n_secrets=$(jq '.hostSecrets | length' "$meta_file")
        if [[ $n_secrets -gt 0 ]]; then
            while IFS= read -r secret_key; do
                local secret_val
                secret_val=$(grep "^${secret_key}=" "$SECRETS_FILE" | head -1 | cut -d= -f2- || true)
                if [[ -n "$secret_val" ]]; then
                    echo "${secret_key}=${secret_val}"
                else
                    warn "hostSecret ${secret_key} not found in $SECRETS_FILE — writing empty value" >&2
                    echo "${secret_key}="
                fi
            done < <(jq -r '.hostSecrets[]' "$meta_file")
        fi

        # Append secrets from the dashboard DB (admin panel).
        local db_secrets
        db_secrets=$(curl -sf "http://127.0.0.1:3200/internal/secrets/${repo}" 2>/dev/null || true)
        if [[ -n "$db_secrets" ]]; then
            echo "$db_secrets"
        fi
    } > "$env_file"
    chmod 644 "$env_file"
}

# -- Container lifecycle ------------------------------------------------------
# `nixos-container run` enters a container through nsenter, so what it runs
# stays in the caller's cgroup (e.g. preview-webhook.service), not the
# container's, and stopping container@<slug> doesn't kill it. nsenter waits in
# the host's PID namespace for its child in the container's, and until that
# child is reaped (an open `preview logs --follow`, or an nsenter that got
# stopped) the container's old init can't finish exiting. The stop then hangs
# until systemd gives up after 90s, and systemd-machined keeps the old
# registration: every later start fails with "Machine '<slug>' already exists"
# and every run with "nsenter: reassociate to namespaces failed: No such
# process" (see #201).

# Args: slug
unit_state() {
    systemctl show -p ActiveState --value "container@$1" 2>/dev/null || true
}

# Args: slug
unit_substate() {
    systemctl show -p SubState --value "container@$1" 2>/dev/null || true
}

# Prints machined's Leader for the container, or nothing if it isn't registered
# (or machined can't be asked; use machine_registered to tell those apart).
# Args: slug
machine_leader() {
    machinectl show -p Leader --value -- "$1" 2>/dev/null || true
}

# Succeeds if machined has a machine by that name. Returns 1 if it doesn't, and
# 2 if machined couldn't be asked, so an error never passes for "gone".
# Args: slug
machine_registered() {
    local out
    out=$(machinectl show -p Leader --value -- "$1" 2>&1) && return 0
    [[ "$out" == *"No machine '$1' known"* ]] && return 1
    return 2
}

# Prints the PIDs in the running container's init.scope. The path comes from the
# unit's own cgroup, so it doesn't matter which slice the container runs in.
# Args: slug
container_init_pids() {
    local cg
    cg=$(systemctl show -p ControlGroup --value "container@$1" 2>/dev/null || true)
    [[ -n "$cg" ]] || return 0
    cat -- "/sys/fs/cgroup${cg}/payload/init.scope/cgroup.procs" 2>/dev/null || true
}

# Succeeds if the PID is one of the list's lines. Pure bash, since grep isn't
# among the wrapper's runtime inputs.
# Args: pid list
pid_in_list() {
    [[ $'\n'"$2"$'\n' == *$'\n'"$1"$'\n'* ]]
}

# Succeeds if the process is in the container unit's cgroup, or was in it when
# that cgroup was deleted (an old init that hasn't finished exiting).
# Args: pid slug
in_container_cgroup() {
    local path
    path=$(sed -n 's/^0:://p' "/proc/$1/cgroup" 2>/dev/null) || return 1
    path=${path% (deleted)}
    [[ "$path" == */"container@$2.service" || "$path" == */"container@$2.service/"* ]]
}

# Kills the processes that share the container's PID or mount namespace from
# outside its cgroup (what `nixos-container run` left there, see above), and
# the nsenter waiting on each. Looks at the namespaces of the running init and
# of machined's Leader, which is the old init when a stop didn't finish.
# Args: slug
kill_container_intruders() {
    local slug="$1" pid id path kind ppid host_pid host_mnt
    local -a roots=() pids=() desc=()
    local -A target=() victims=()
    readarray -t roots < <(container_init_pids "$slug")
    pid=$(machine_leader "$slug")
    [[ -n "$pid" ]] && roots+=("$pid")
    host_pid=$(stat -L -c %i /proc/1/ns/pid) || return 0
    host_mnt=$(stat -L -c %i /proc/1/ns/mnt) || return 0
    for pid in "${roots[@]}"; do
        # A recycled PID would point at another process's namespaces.
        in_container_cgroup "$pid" "$slug" || continue
        if id=$(stat -L -c %i "/proc/$pid/ns/pid" 2>/dev/null) && [[ "$id" != "$host_pid" ]]; then
            target["pid:$id"]=1
        fi
        if id=$(stat -L -c %i "/proc/$pid/ns/mnt" 2>/dev/null) && [[ "$id" != "$host_mnt" ]]; then
            target["mnt:$id"]=1
        fi
    done
    [[ ${#target[@]} -gt 0 ]] || return 0

    while read -r path id; do
        kind=${path##*/}
        [[ -n "${target["$kind:$id"]:-}" ]] || continue
        pid=${path#/proc/}
        pid=${pid%%/*}
        [[ "$pid" != "$$" && "$pid" != "$BASHPID" ]] || continue
        in_container_cgroup "$pid" "$slug" && continue
        victims[$pid]=1
        # The nsenter that forked it into the namespace waits from outside it,
        # so only its mount namespace matches, and only while the container runs.
        if [[ "$kind" == pid ]]; then
            ppid=$(sed -n 's/^PPid:[[:space:]]*//p' "/proc/$pid/status" 2>/dev/null || true)
            if [[ -n "$ppid" && "$ppid" != 1 && "$(cat "/proc/$ppid/comm" 2>/dev/null || true)" == nsenter ]] &&
                ! in_container_cgroup "$ppid" "$slug"; then
                victims[$ppid]=1
            fi
        fi
    done < <(stat -L -c '%n %i' /proc/[0-9]*/ns/pid /proc/[0-9]*/ns/mnt 2>/dev/null || true)
    [[ ${#victims[@]} -gt 0 ]] || return 0

    pids=("${!victims[@]}")
    for pid in "${pids[@]}"; do
        desc+=("${pid}:$(cat "/proc/$pid/comm" 2>/dev/null || echo '?')")
    done
    warn "Killing processes left in container '$slug' by nixos-container run: ${desc[*]}" >&2
    # KILL right away rather than TERM first: waiting between the two is what
    # would let an exited process's PID be reused before the KILL. What's left is
    # the moment between the /proc scan and this kill, which a pidfd wouldn't
    # close either (it would be opened after the scan too). KILL also ends a
    # stopped nsenter without continuing it.
    kill -KILL "${pids[@]}" 2>/dev/null || true
    return 0
}

# Clears systemd-machined's registration of a container whose unit is down.
# Such a registration is left when the old init couldn't finish exiting (see
# above), and makes every start fail. Killing what holds that init lets it exit,
# and machined then drops the registration itself. If it doesn't, asks machined
# to unregister just this machine, which leaves every other machine alone.
# Args: slug
clear_stale_registration() {
    local slug="$1" state leader i rc=0
    if ! valid_slug "$slug"; then
        error "Invalid preview slug '$slug'."
        return 1
    fi
    machine_registered "$slug" || rc=$?
    case "$rc" in
        0) ;;
        1) return 0 ;;
        *) error "Couldn't ask systemd-machined about '$slug'."; return 1 ;;
    esac
    leader=$(machine_leader "$slug")
    state=$(unit_state "$slug")
    if [[ "$state" == activating && "$(unit_substate "$slug")" == auto-restart ]]; then
        # Waiting to retry a start this registration made fail.
        timeout 30 systemctl stop "container@$slug" || true
        state=$(unit_state "$slug")
    fi
    # Anything else is a container that is up or on its way, with a
    # registration of its own (check_machine_leader verifies it).
    [[ "$state" == inactive || "$state" == failed ]] || return 0

    warn "Container '$slug' isn't running (unit $state), but systemd-machined still has its old registration (Leader $leader); clearing it." >&2
    kill_container_intruders "$slug"
    for i in {1..10}; do
        rc=0
        machine_registered "$slug" || rc=$?
        [[ "$rc" == 1 ]] && return 0
        sleep 1
    done
    warn "The old init of '$slug' (PID $leader) didn't exit; asking systemd-machined to unregister it." >&2
    # Unlike TerminateMachine (machinectl terminate), this kills nothing, so it
    # works while the old init can't exit.
    if ! busctl call org.freedesktop.machine1 /org/freedesktop/machine1 \
            org.freedesktop.machine1.Manager UnregisterMachine s "$slug"; then
        error "systemd-machined refused to unregister '$slug'."
        return 1
    fi
    rc=0
    machine_registered "$slug" || rc=$?
    if [[ "$rc" != 1 ]]; then
        error "systemd-machined still has a registration for '$slug'."
        return 1
    fi
}

# An nspawn that was killed leaves its unix-export tmpfs mounted, and the next
# one refuses to start while that mount point exists. Its path moved between
# systemd versions (258 vs 262), so both are tried. Only touched while the unit
# is down, so it can't be a running nspawn's.
# Args: slug
remove_nspawn_leftovers() {
    local slug="$1" state dir
    state=$(unit_state "$slug")
    [[ "$state" == inactive || "$state" == failed ]] || return 0
    for dir in "/run/systemd/nspawn/unix-export/$slug" "/run/systemd/nspawn/$slug/unix-export"; do
        [[ -d "$dir" ]] || continue
        if mountpoint -q -- "$dir"; then
            umount -- "$dir" || true
        fi
        rmdir -- "$dir" 2>/dev/null || true
    done
}

# Stops the container without hanging on processes left inside it, and clears a
# stale machined registration. Returns 1 only if the container is still up.
# Args: slug
stop_container() {
    local slug="$1" state i
    state=$(unit_state "$slug")
    if [[ -n "$state" && "$state" != inactive && "$state" != failed ]]; then
        kill_container_intruders "$slug"
        # A preview stops in seconds; systemd would wait 90s before killing it.
        if ! timeout 60 nixos-container stop "$slug" >/dev/null 7>&-; then
            warn "Container '$slug' didn't stop within 60s; killing it." >&2
            kill_container_intruders "$slug"
            systemctl kill --signal=SIGKILL "container@$slug" 2>/dev/null || true
            for i in {1..30}; do
                state=$(unit_state "$slug")
                [[ "$state" == inactive || "$state" == failed ]] && break
                sleep 1
            done
        fi
        state=$(unit_state "$slug")
        if [[ "$state" != inactive && "$state" != failed ]]; then
            error "Container '$slug' is still ${state:-in an unknown state} after being killed."
            return 1
        fi
        # Killed or failed: don't leave it listed as a failed unit.
        [[ "$state" == failed ]] && systemctl reset-failed "container@$slug" 2>/dev/null || true
    fi
    remove_nspawn_leftovers "$slug"
    # The container is down, which is all callers need: start_container clears
    # the registration again and fails if it can't.
    clear_stale_registration "$slug" ||
        warn "Container '$slug' stopped, but its systemd-machined registration wasn't cleared; the next start retries it." >&2
    return 0
}

# nixos-container start, after clearing a stale registration that would make it fail.
# Args: slug
start_container() {
    local slug="$1"
    clear_stale_registration "$slug" || return 1
    # Starts that kept failing leave the unit start-limited.
    systemctl reset-failed "container@$slug" 2>/dev/null || true
    remove_nspawn_leftovers "$slug"
    nixos-container start "$slug"
}

# Fails if systemd-machined's registration for the container is stale: its
# Leader isn't the container's init, or the container is down (or restarting
# after failed starts) and machined still lists it. `nixos-container run`
# resolves the leader through machined, so then every run fails. Newer nspawn
# (systemd 262) boots the container anyway when it can't register, so a stale
# Leader shows up while the unit is still activating. Passes while the
# container is starting, or down without a registration, where nixos-container
# run reports the problem itself. Also fails for a slug `preview create`
# couldn't have produced, since the slug goes into a sysfs path and a
# machinectl argument.
# Args: slug
check_machine_leader() {
    local slug="$1"
    if ! valid_slug "$slug"; then
        error "Invalid preview slug '$slug'."
        return 1
    fi
    local state substate leader init_pids
    state=$(unit_state "$slug")
    leader=$(machine_leader "$slug")
    init_pids=$(container_init_pids "$slug")
    # init.scope can briefly hold other PIDs while the container boots, and the
    # file isn't ordered, so look for the leader anywhere in it.
    if [[ -n "$leader" && -n "$init_pids" ]] && ! pid_in_list "$leader" "$init_pids"; then
        error "Container '$slug' has a stale systemd-machined registration (Leader $leader, but its init is $(head -1 <<< "$init_pids"))."
        error "Run 'preview restart $slug' to clear the registration and start it again."
        return 1
    fi
    if [[ "$state" != active ]]; then
        substate=$(unit_substate "$slug")
        if [[ -n "$leader" && "$substate" == auto-restart ]]; then
            error "Container '$slug' keeps failing to start, because systemd-machined still has its old registration (Leader $leader)."
            error "Run 'preview restart $slug' to clear the registration and start it again."
            return 1
        fi
        if [[ -n "$leader" ]] && [[ "$state" == inactive || "$state" == failed ]]; then
            error "Container '$slug' isn't running (unit $state), but systemd-machined still has its old registration (Leader $leader), so it can't start."
            error "Run 'preview restart $slug' to clear the registration and start it again."
            return 1
        fi
        return 0
    fi
    if [[ -z "$init_pids" ]]; then
        error "Container '$slug' is running, but its init isn't in its cgroup's init.scope."
        return 1
    fi
    if [[ -z "$leader" ]]; then
        # Another preview's clear_stale_registration may be restarting machined.
        sleep 1
        leader=$(machine_leader "$slug")
    fi
    if [[ -z "$leader" ]]; then
        error "Container '$slug' is running, but isn't registered with systemd-machined, so nixos-container run can't reach it."
        error "Run 'preview restart $slug' to start it again."
        return 1
    fi
    # The check above, for a Leader that was missing on the first read.
    if ! pid_in_list "$leader" "$init_pids"; then
        error "Container '$slug' has a stale systemd-machined registration (Leader $leader, but its init is $(head -1 <<< "$init_pids"))."
        error "Run 'preview restart $slug' to clear the registration and start it again."
        return 1
    fi
}

# nixos-container run, after checking the container is reachable through machined.
# Args: slug -- cmd...
container_run() {
    local slug="$1"
    shift
    check_machine_leader "$slug" || return 1
    nc_run "$slug" "$@"
}

# Reads service names from meta JSON and starts them via nixos-container run.
# Returns non-zero, after reporting why, if the services couldn't be started.
# Args: slug meta_file
start_container_services() {
    local slug="$1" meta_file="$2"
    local setup_service
    setup_service=$(jq -r '.setupService' "$meta_file")
    local -a app_services
    readarray -t app_services < <(jq -r '.appServices[]' "$meta_file")
    # They go to systemctl as arguments: unit names only, never options
    # (`--host=...` would make it ssh out). Wake runs this on any visit.
    local unit
    for unit in "$setup_service" "${app_services[@]}"; do
        if ! valid_unit_name "$unit"; then
            error "'$slug' has an invalid service name in ${meta_file}: '${unit:0:64}'"
            return 1
        fi
    done

    # `nixos-container start` returns before the container's network is usable;
    # setup services that download dependencies fail with "Could not resolve host".
    local i resolved=0
    for i in {1..30}; do
        # A stale registration doesn't clear itself, so don't wait it out.
        check_machine_leader "$slug" || return 1
        if nc_run "$slug" -- getent hosts github.com &>/dev/null; then
            resolved=1
            break
        fi
        sleep 2
    done
    if [[ $resolved -eq 0 ]]; then
        warn "Container '$slug' couldn't resolve github.com after 60s; starting its services anyway."
    fi

    # --no-block queues the jobs and returns, instead of waiting for setup to finish.
    if ! container_run "$slug" -- systemctl start --no-block -- "$setup_service" "${app_services[@]}"; then
        error "Failed to start services for '$slug': $setup_service ${app_services[*]}"
        return 1
    fi
}

# -- Meta helpers -------------------------------------------------------------

get_meta_file() {
    local slug="$1"
    echo "$PREVIEW_DIR/${slug}.meta"
}

# Reads setup/app service names from .meta file, with legacy .type fallback.
read_service_names() {
    local slug="$1"
    local meta_file="$PREVIEW_DIR/${slug}.meta"

    if [[ -f "$meta_file" ]]; then
        SETUP_SERVICE=$(jq -r '.setupService' "$meta_file")
        readarray -t APP_SERVICES < <(jq -r '.appServices[]' "$meta_file")
    else
        # Legacy fallback for previews created before the meta-based architecture.
        # All new previews use preview-config.nix and produce a .meta file.
        SETUP_SERVICE="setup-preview"
        APP_SERVICES=("preview-app")
    fi
}

# -- Sleep and wake -----------------------------------------------------------
# A stopped container costs no RAM, and its build survives on disk, so an idle
# preview is put to sleep (`preview sleep`, or `preview sleep-idle` from a
# timer) and woken by its next request (`preview wake`, run by the waker in
# preview-webhook that Caddy routes a sleeping preview to).

is_asleep() {
    [[ -f "$SLEEP_DIR/$1" ]]
}

mark_active() {
    touch "$ACTIVITY_DIR/$1"
}

# Prints the unix time of the preview's last request, create, update or wake.
last_activity() {
    local slug="$1" latest=0 f t
    for f in "$ACTIVITY_DIR/$slug" "$CADDY_LOG_DIR/${slug}@"*; do
        [[ -e "$f" ]] || continue
        t=$(stat -c %Y -- "$f") || continue
        if [[ $t -gt $latest ]]; then
            latest=$t
        fi
    done
    echo "$latest"
}

# Prints a duration in seconds: plain seconds, or a number with s/m/h/d.
# Empty means 0. Fails on anything else.
parse_duration() {
    local d="$1"
    [[ -z "$d" ]] && { echo 0; return 0; }
    [[ "$d" =~ ^([0-9]+)([smhd]?)$ ]] || return 1
    local n=$((10#${BASH_REMATCH[1]}))
    case "${BASH_REMATCH[2]}" in
        ""|s) echo "$n" ;;
        m) echo $(( n * 60 )) ;;
        h) echo $(( n * 3600 )) ;;
        d) echo $(( n * 86400 )) ;;
    esac
}

# Prints the setup service's state inside the container (active, activating,
# ...), or nothing if it can't be read. Goes through the container's systemd
# over D-Bus, so nothing is left running inside it.
setup_service_state() {
    local slug="$1" setup
    setup=$(jq -r '.setupService' "$PREVIEW_DIR/${slug}.meta")
    # Runs as root on the host: not an option (e.g. --host=...), only a unit.
    valid_unit_name "$setup" || return 0
    timeout 30 systemctl --machine="$slug" show -p ActiveState --value -- "$setup" </dev/null 2>/dev/null || true
}

# Prints every container port the preview's routes use, one per line.
route_ports() {
    local port
    while IFS= read -r port; do
        if valid_port "$port"; then
            echo "$port"
        else
            warn "Ignoring invalid route port '${port:0:32}' in $1." >&2
        fi
    done < <(jq -r '[.routes[].port] + [(.extraHosts // [])[].routes[].port] | unique | .[]' "$1")
}

# Whether Caddy has a connection open to the app, e.g. a WebSocket or an SSE
# stream: Caddy logs those only when they close, so their log is no sign of
# activity while they're open.
# Args: container_ip meta_file
has_open_connections() {
    local ip="$1" meta_file="$2" port filter=""
    while IFS= read -r port; do
        filter+="${filter:+ or }dport = :${port}"
    done < <(route_ports "$meta_file")
    [[ -n "$filter" ]] || return 1
    [[ -n "$(ss -tnH state established dst "$ip" "( ${filter} )" 2>/dev/null)" ]]
}

# Whether the preview's Caddy config has the access logs this version writes.
# Previews created before sleep existed don't, until their config is rewritten.
caddy_has_access_log() {
    grep -qF "output file ${CADDY_LOG_DIR}/${1}@" "${CADDY_DIR}/${1}.caddy" 2>/dev/null
}

# Waits for the app behind the main host's "/" route (what a visitor most
# likely asked for) for up to `seconds`, then gives the preview's other route
# ports PREVIEW_WAKE_GRACE seconds (default 20). A port that never answers,
# such as a service listening only on the container's localhost, would
# otherwise hold every wake for the whole timeout.
# Args: container_ip meta_file seconds
wait_for_app() {
    local ip="$1" meta_file="$2" seconds="$3" main_port grace
    main_port=$(jq -r '[.routes[] | select(.path == "/") | .port][0] // .routes[0].port // empty' "$meta_file")
    valid_port "$main_port" || main_port=""
    if [[ -n "$main_port" ]]; then
        wait_for_ports "$ip" "$seconds" "$main_port" || return 1
    fi
    local -a others
    readarray -t others < <(route_ports "$meta_file" | grep -vx -- "${main_port:-none}")
    [[ ${#others[@]} -gt 0 ]] || return 0
    grace=$(parse_duration "${PREVIEW_WAKE_GRACE:-20}") || grace=20
    wait_for_ports "$ip" "$grace" "${others[@]}"
}

# Waits until each port answers HTTP (any status), for `seconds` in all.
# Args: container_ip seconds port...
wait_for_ports() {
    local ip="$1" seconds="$2"
    shift 2
    local deadline=$(( SECONDS + seconds )) port code
    for port in "$@"; do
        while true; do
            code=$(curl -s -o /dev/null -m 5 -w '%{http_code}' "http://${ip}:${port}/" 2>/dev/null || true)
            [[ -n "$code" && "$code" != "000" ]] && break
            if [[ $SECONDS -ge $deadline ]]; then
                warn "Port ${port} didn't answer within ${seconds}s."
                return 1
            fi
            sleep 1
        done
    done
}

# Routes the preview to the waker, then stops its container. Caller holds the
# preview's lock. Marks it asleep only once Caddy routes it to the waker, and
# keeps the mark if the stop fails, so its next request runs `preview wake`.
# Args: slug
sleep_preview() {
    local slug="$1"
    local _slot _host_ip local_ip _repo _branch
    read -r _slot _host_ip local_ip _repo _branch < "$PREVIEW_DIR/$slug" || return 1
    local meta_file="$PREVIEW_DIR/${slug}.meta"
    if [[ ! -f "$meta_file" ]]; then
        error "'$slug' has no ${slug}.meta (created by an old tekton), so it can't sleep."
        return 1
    fi
    local domain="${PREVIEW_DOMAIN:-preview.example.com}"

    if ! write_caddy_config "$slug" "$local_ip" "$domain" "$meta_file" asleep; then
        # Put the file back, so the next reload doesn't send it to the waker.
        write_caddy_config "$slug" "$local_ip" "$domain" "$meta_file" awake || true
        error "Couldn't route '$slug' to the waker; leaving it running."
        return 1
    fi
    touch "$SLEEP_DIR/$slug"
    info "Stopping container '$slug'..."
    # Not a plain `nixos-container stop`: an open `preview logs --follow` would
    # hang it and leave a stale machined registration (see "Container lifecycle").
    if ! stop_container "$slug"; then
        # It fails only if the container is still up. Route it back to the app
        # and clear the mark, so it keeps serving and the next sleep-idle run
        # tries again (it skips previews marked asleep). If Caddy can't be
        # reloaded, the waker keeps the route, and its wake fixes things up.
        if write_caddy_config "$slug" "$local_ip" "$domain" "$meta_file" awake; then
            rm -f "$SLEEP_DIR/$slug"
        fi
        error "Couldn't stop container '$slug'; it keeps running, and will be retried."
        return 1
    fi
}

# Starts the container and its services, waits for the app (unless "nowait"),
# then routes the preview back to it. Caller holds the preview's lock. Clears
# the sleep mark only once Caddy routes to the app, so a failed wake is retried
# by the next request.
# Args: slug [nowait]
wake_preview() {
    local slug="$1" mode="${2:-}"
    local _slot _host_ip local_ip _repo _branch
    read -r _slot _host_ip local_ip _repo _branch < "$PREVIEW_DIR/$slug" || return 1
    local meta_file="$PREVIEW_DIR/${slug}.meta"
    local domain="${PREVIEW_DOMAIN:-preview.example.com}"

    if [[ "$(unit_state "$slug")" != active ]]; then
        info "Starting container '$slug'..."
        start_container "$slug" || { error "Couldn't start container '$slug'."; return 1; }
    fi
    # Even when the container is already up: services don't start with it, and
    # a wake interrupted after the container started left them stopped.
    # Starting running services does nothing.
    start_container_services "$slug" "$meta_file" || return 1

    if [[ "$mode" != nowait ]]; then
        local wake_timeout
        wake_timeout=$(parse_duration "${PREVIEW_WAKE_TIMEOUT:-300}") || wake_timeout=300
        info "Waiting up to ${wake_timeout}s for '$slug' to answer..."
        # Route it to the app anyway after that: a 502 says more than a
        # "waking up" page that never ends.
        wait_for_app "$local_ip" "$meta_file" "$wake_timeout" || true
    fi

    write_caddy_config "$slug" "$local_ip" "$domain" "$meta_file" awake || return 1
    rm -f "$SLEEP_DIR/$slug"
    mark_active "$slug"
}

cmd_sleep() {
    local slug="${1:-}"
    [[ -n "$slug" ]] || fatal "Usage: preview sleep <slug>"

    ensure_root
    ensure_dirs
    load_secrets
    lock_slug "$slug"
    [[ -f "$PREVIEW_DIR/$slug" ]] || fatal "Preview '$slug' not found."

    if is_asleep "$slug"; then
        info "Preview '$slug' is already asleep."
        return
    fi
    sleep_preview "$slug" || fatal "Couldn't put '$slug' to sleep (see above)."
    success "Preview '$slug' is asleep. Its next request wakes it."
}

cmd_wake() {
    local slug="${1:-}"
    [[ -n "$slug" ]] || fatal "Usage: preview wake <slug>"

    ensure_root
    ensure_dirs
    load_secrets
    lock_slug "$slug"
    [[ -f "$PREVIEW_DIR/$slug" ]] || fatal "Preview '$slug' not found."
    [[ -f "$PREVIEW_DIR/${slug}.meta" ]] || fatal "'$slug' has no ${slug}.meta (created by an old tekton)."

    if ! is_asleep "$slug" && [[ "$(unit_state "$slug")" == active ]]; then
        # The waker only runs this when Caddy sent it a request, so Caddy may
        # still be serving the waker routes (e.g. a reload failed): rewrite
        # and reload them either way.
        local _slot _host_ip local_ip _repo _branch
        read -r _slot _host_ip local_ip _repo _branch < "$PREVIEW_DIR/$slug"
        write_caddy_config "$slug" "$local_ip" "${PREVIEW_DOMAIN:-preview.example.com}" \
            "$PREVIEW_DIR/${slug}.meta" awake
        info "Preview '$slug' is already awake."
        return
    fi
    wake_preview "$slug" || fatal "Couldn't wake '$slug' (see above)."
    success "Preview '$slug' is awake."
}

# Puts every preview that has had no request for the idle timeout to sleep.
# Run by preview-sleep-idle.timer; does nothing while the timeout isn't set
# in the dashboard or the dashboard can't be reached.
cmd_sleep_idle() {
    ensure_root
    ensure_dirs
    load_secrets

    # Set by admins in the dashboard (Admin → Previews).
    local settings idle_timeout
    if ! settings=$(curl -sf --max-time 10 "http://127.0.0.1:3200/internal/preview-settings"); then
        warn "Couldn't read the preview settings from the dashboard; not putting any preview to sleep."
        return
    fi
    # A dashboard older than this script answers this path with its web app's
    # HTML (e.g. mid-deploy, before it's restarted): treat that like no answer.
    idle_timeout=$(jq -r '.idle_timeout_seconds // 0' <<< "$settings" 2>/dev/null) || idle_timeout=""
    if [[ ! "$idle_timeout" =~ ^[0-9]+$ ]]; then
        warn "The dashboard didn't return a valid idle timeout; not putting any preview to sleep. Got: ${settings:0:200}"
        return
    fi
    if [[ $idle_timeout -eq 0 ]]; then
        info "Idle sleep is off (Admin → Previews in the dashboard)."
        return
    fi

    local slug now last rc slept=0 failed=0
    while IFS= read -r slug; do
        valid_slug "$slug" || continue
        is_asleep "$slug" && continue
        [[ -f "$PREVIEW_DIR/${slug}.meta" ]] || continue
        if [[ ! -e "$ACTIVITY_DIR/$slug" ]] || ! caddy_has_access_log "$slug"; then
            # Created before sleep existed: its idle time starts now, and its
            # Caddy config gets the access log its requests are counted from.
            # Decided by the config, not the activity file: an update since
            # this was deployed touched that without adding the log.
            (
                lock_slug "$slug" nowait || exit 0
                read -r _ _ local_ip _ _ < "$PREVIEW_DIR/$slug" || exit 1
                mark_active "$slug"
                write_caddy_config "$slug" "$local_ip" "${PREVIEW_DOMAIN:-preview.example.com}" \
                    "$PREVIEW_DIR/${slug}.meta" || exit 1
            ) || warn "Couldn't add an access log to '$slug'."
            continue
        fi
        now=$(date +%s)
        last=$(last_activity "$slug")
        [[ $(( now - last )) -ge $idle_timeout ]] || continue
        [[ "$(unit_state "$slug")" == active ]] || continue

        # In a subshell, so the lock is scoped to this preview. `set -e` is
        # off in there (it runs under ||), so every step checks for itself.
        rc=0
        (
            lock_slug "$slug" nowait || exit 3
            # A request, update or wake may have come in since the check.
            is_asleep "$slug" && exit 5
            [[ $(( $(date +%s) - $(last_activity "$slug") )) -ge $idle_timeout ]] || exit 5
            read -r _ _ local_ip _ _ < "$PREVIEW_DIR/$slug" || exit 1
            has_open_connections "$local_ip" "$PREVIEW_DIR/${slug}.meta" && exit 7
            case "$(setup_service_state "$slug")" in
                activating|reloading) exit 4 ;;
                "") exit 6 ;;
            esac
            info "Preview '$slug' has been idle for $(( ($(date +%s) - last) / 60 )) minutes; putting it to sleep."
            sleep_preview "$slug" || exit 1
        ) || rc=$?
        case $rc in
            0) slept=$((slept + 1)) ;;
            3) info "Skipping '$slug': another operation on it is running." ;;
            4) info "Skipping '$slug': it's building." ;;
            5) ;;
            6) warn "Skipping '$slug': couldn't read its setup service's state." ;;
            7) info "Skipping '$slug': it has open connections (e.g. a WebSocket)." ;;
            *) warn "Couldn't put '$slug' to sleep."; failed=$((failed + 1)) ;;
        esac
    done < <(list_slugs)

    [[ $failed -eq 0 ]] || fatal "Put $slept previews to sleep; $failed failed (see above)."
    success "Put $slept idle previews to sleep."
}

# -- Commands -----------------------------------------------------------------

cmd_build() {
    local repo="" branch=""

    while [[ $# -gt 0 ]]; do
        case "$1" in
            *)
                if [[ -z "$repo" ]]; then repo="$1"
                elif [[ -z "$branch" ]]; then branch="$1"
                else fatal "Unknown argument: $1"
                fi
                shift
                ;;
        esac
    done

    if [[ -z "$repo" ]] || [[ -z "$branch" ]]; then
        fatal "Usage: preview build <owner/repo> <branch>"
    fi
    validate_repo_branch "$repo" "$branch"

    ensure_root
    ensure_dirs
    load_secrets

    local github_token
    github_token=$(get_github_token "$repo")

    local commit_sha
    commit_sha=$(get_commit_sha "$repo" "$branch" "$github_token")
    info "Building from commit ${commit_sha:0:8}"

    local config_file
    config_file=$(get_or_fetch_config "$repo" "$branch" "$commit_sha" "$github_token")

    local admin_ssh_key="${ADMIN_SSH_KEY:-}"
    if [[ -z "$admin_ssh_key" ]]; then
        fatal "ADMIN_SSH_KEY not set in $SECRETS_FILE"
    fi

    build_preview_closure "$config_file" "$commit_sha" "$admin_ssh_key"
    success "Preview closure for ${repo}@${branch} (${commit_sha:0:8}) built and cached."
}

cmd_create() {
    local repo="" branch="" slug=""

    while [[ $# -gt 0 ]]; do
        case "$1" in
            --slug) slug="$2"; shift 2 ;;
            *)
                if [[ -z "$repo" ]]; then repo="$1"
                elif [[ -z "$branch" ]]; then branch="$1"
                else fatal "Unknown argument: $1"
                fi
                shift
                ;;
        esac
    done

    if [[ -z "$repo" ]] || [[ -z "$branch" ]]; then
        fatal "Usage: preview create <owner/repo> <branch> [--slug <slug>]"
    fi
    validate_repo_branch "$repo" "$branch"

    ensure_root
    ensure_dirs
    load_secrets

    # Generate slug from repo+branch if not provided
    if [[ -z "$slug" ]]; then
        local repo_name="${repo##*/}"
        local safe_branch="${branch//\//-}"
        slug="${repo_name}-${safe_branch}"
    fi

    # Sanitize slug (lowercase, alphanumeric + hyphens only)
    slug=$(echo "$slug" | tr '[:upper:]' '[:lower:]' | sed 's/[^a-z0-9-]/-/g' | sed 's/--*/-/g' | sed 's/^-//' | sed 's/-$//')

    lock_slug "$slug"

    if [[ -f "$PREVIEW_DIR/$slug" ]]; then
        fatal "Preview '$slug' already exists. Use 'preview destroy $slug' first."
    fi
    # Left by a preview of the same slug that wasn't fully destroyed.
    rm -f "$SLEEP_DIR/$slug"

    local domain="${PREVIEW_DOMAIN:-preview.example.com}"
    local admin_ssh_key="${ADMIN_SSH_KEY:-}"
    if [[ -z "$admin_ssh_key" ]]; then
        fatal "ADMIN_SSH_KEY not set in $SECRETS_FILE"
    fi

    # Get GitHub token (host-side only: it never enters the container)
    local github_token
    github_token=$(get_github_token "$repo")

    # Get commit SHA (cache key for this deploy)
    local commit_sha
    commit_sha=$(get_commit_sha "$repo" "$branch" "$github_token")
    info "Deploying commit ${commit_sha:0:8} of ${repo}@${branch}"

    # Fetch config (cached by commit SHA)
    local config_file
    config_file=$(get_or_fetch_config "$repo" "$branch" "$commit_sha" "$github_token")

    # Fetch the code now, while the token is fresh; it's sent in after the build.
    mirror_fetch "$repo" "$branch" "$commit_sha" "$github_token"

    # Build closure (two parallel nix builds: toplevel + previewMeta)
    build_preview_closure "$config_file" "$commit_sha" "$admin_ssh_key"

    # Read meta from nix store and copy to preview dir
    local meta_store_path
    meta_store_path=$(cat "$CLOSURE_CACHE_DIR/${commit_sha}.meta-path")
    local meta_file="$PREVIEW_DIR/${slug}.meta"
    cp "$meta_store_path" "$meta_file"

    # Validate required meta fields
    for field in setupService appServices database routes; do
        if ! jq -e ".${field}" "$meta_file" >/dev/null 2>&1; then
            fatal "preview-config.nix is missing required meta field: ${field}"
        fi
    done

    # Get the built system path
    local system_path
    system_path=$(cat "$CLOSURE_CACHE_DIR/${commit_sha}.toplevel")

    # Allocate IP (atomic to prevent concurrent creates getting the same slot)
    # claim_slot writes the tracking file under flock so no other create can
    # race for the same slot.
    local slot
    slot=$(claim_slot "$PREVIEW_DIR/$slug" "$repo" "$branch")
    read -r _slot host_ip local_ip _rest < "$PREVIEW_DIR/$slug"

    info "Creating preview '$slug' (host=$host_ip, container=$local_ip)..."

    # Create PostgreSQL database on the host if requested by meta
    local db_pass="" db_name="" db_user=""
    local db_mode
    db_mode=$(jq -r '.database' "$meta_file")
    if [[ "$db_mode" == "host" ]]; then
        db_name="preview_${slug//-/_}"
        db_user="preview_${slug//-/_}"
        db_pass=$(create_db "$slug")
    fi

    # Guard against concurrent creates that raced past the earlier file-existence check
    if nixos-container status "$slug" &>/dev/null; then
        fatal "Preview '$slug' was already created by a concurrent request. Aborting."
    fi

    # Create the container
    nixos-container create "$slug" \
        --system-path "$system_path" \
        --host-address "$host_ip" \
        --local-address "$local_ip"

    # Write container environment files
    write_env_files "$slug" "$repo" "$branch" "$domain" "$host_ip" "$db_mode" "$db_pass" "$meta_file"
    echo "$commit_sha" > "$PREVIEW_DIR/${slug}.sha"

    # Start the container
    start_container "$slug" || fatal "Couldn't start container '$slug' (see above)."

    # Put the code in the container before setup runs, then queue setup and
    # app services.
    local started=1
    if ! sync_code "$slug" "$repo" "$branch" "$commit_sha"; then
        started=0
    elif ! start_container_services "$slug" "$meta_file"; then
        started=0
    fi

    # Write Caddy config from meta routes
    mark_active "$slug"
    write_caddy_config "$slug" "$local_ip" "$domain" "$meta_file"

    if [[ $started -eq 0 ]]; then
        # Don't leave a half-created preview behind: the caller sees a failure
        # and its retry would stop at "already exists".
        error "Preview '$slug' was created, but couldn't be started (see above). Removing it."
        cmd_destroy "$slug"
        exit 1
    fi

    local preview_url="https://${slug}.${domain}"

    success "Preview '$slug' created and starting."
    echo ""
    echo -e "  ${BOLD}URL:${NC}           ${preview_url}"

    # Print extra host URLs
    local n_extra
    n_extra=$(jq '.extraHosts | length' "$meta_file")
    for ((i=0; i<n_extra; i++)); do
        local prefix
        prefix=$(jq -r ".extraHosts[${i}].prefix" "$meta_file")
        echo -e "  ${BOLD}URL:${NC}           https://${prefix}-${slug}.${domain}"
    done

    echo -e "  ${BOLD}Container IP:${NC}  $local_ip"
    echo -e "  ${BOLD}Repo:${NC}          $repo"
    echo -e "  ${BOLD}Branch:${NC}        $branch"
    echo -e "  ${BOLD}Commit:${NC}        ${commit_sha:0:8}"
    echo ""
    echo -e "  ${CYAN}The app is building. Check progress with: preview logs $slug --follow${NC}"
    echo ""
}

cmd_destroy() {
    local slug="${1:-}"
    if [[ -z "$slug" ]]; then
        fatal "Usage: preview destroy <slug>"
    fi

    ensure_root
    lock_slug "$slug"

    if [[ ! -f "$PREVIEW_DIR/$slug" ]]; then
        fatal "Preview '$slug' not found."
    fi

    local _slot _host_ip _local_ip repo="" branch=""
    read -r _slot _host_ip _local_ip repo branch < "$PREVIEW_DIR/$slug" || true

    info "Destroying preview '$slug'..."

    # Stop first: if it won't stop, the preview keeps its route.
    stop_container "$slug" || fatal "Container '$slug' won't stop (see above); not destroying it."
    remove_caddy_config "$slug"
    rm -f "$SLEEP_DIR/$slug" "$ACTIVITY_DIR/$slug"
    # Empty the access logs rather than delete them: Caddy keeps them open after
    # the site is gone, and would go on writing to the deleted file for a new
    # preview with this slug, which would then look idle however busy it is.
    # Root here, in a directory caddy owns: don't follow a link it planted.
    local log
    for log in "$CADDY_LOG_DIR/${slug}@"*; do
        if [[ -f "$log" && ! -L "$log" ]]; then
            truncate -s 0 -- "$log"
        fi
    done

    nixos-container destroy "$slug"
    # Clean up stale veth interface if the kernel didn't remove it
    ip link delete "ve-${slug}" 2>/dev/null || true

    # Drop PostgreSQL database if it was on the host
    local meta_file="$PREVIEW_DIR/${slug}.meta"
    local db_mode="container"
    if [[ -f "$meta_file" ]]; then
        db_mode=$(jq -r '.database' "$meta_file")
    else
        # Legacy fallback: previews before meta-based architecture used host DB
        db_mode="host"
    fi
    if [[ "$db_mode" == "host" ]]; then
        drop_db "$slug"
    fi

    # Remove tracking files (including legacy .type)
    rm -f "$PREVIEW_DIR/$slug" \
          "$PREVIEW_DIR/${slug}.meta" \
          "$PREVIEW_DIR/${slug}.sha" \
          "$PREVIEW_DIR/${slug}.type"

    if valid_repo "$repo" && valid_branch "$branch"; then
        mirror_forget_branch "$repo" "$branch"
    fi

    success "Preview '$slug' destroyed."
}

cmd_update() {
    local slug="${1:-}"
    if [[ -z "$slug" ]]; then
        fatal "Usage: preview update <slug>"
    fi

    ensure_root
    ensure_dirs
    load_secrets
    # Waits for a running create/update of this preview, then reads its state.
    lock_slug "$slug"

    if [[ ! -f "$PREVIEW_DIR/$slug" ]]; then
        fatal "Preview '$slug' not found."
    fi

    # Read tracking file
    local slot host_ip local_ip repo branch
    read -r slot host_ip local_ip repo branch < "$PREVIEW_DIR/$slug"

    # Remove any token left by older tekton versions, even if nothing changed.
    scrub_preview "$slug" "$repo" || warn "Could not fully scrub GitHub tokens from '$slug'."
    validate_repo_branch "$repo" "$branch"

    local domain="${PREVIEW_DOMAIN:-preview.example.com}"
    local admin_ssh_key="${ADMIN_SSH_KEY:-}"
    if [[ -z "$admin_ssh_key" ]]; then
        fatal "ADMIN_SSH_KEY not set in $SECRETS_FILE"
    fi

    local github_token
    github_token=$(get_github_token "$repo")

    # Fetch latest commit SHA from GitHub
    local new_sha
    new_sha=$(get_commit_sha "$repo" "$branch" "$github_token")

    # Compare with stored SHA — exit early if unchanged
    local old_sha=""
    local sha_file="$PREVIEW_DIR/${slug}.sha"
    if [[ -f "$sha_file" ]]; then
        old_sha=$(cat "$sha_file")
    fi

    if [[ -n "$old_sha" ]] && [[ "$old_sha" == "$new_sha" ]]; then
        info "No new commits for '$slug' (${new_sha:0:8}). Nothing to do."
        return
    fi

    info "Updating preview '$slug': ${old_sha:0:8} → ${new_sha:0:8}"

    # Fetch config, code and build closure for the new commit
    local config_file
    config_file=$(get_or_fetch_config "$repo" "$branch" "$new_sha" "$github_token")
    mirror_fetch "$repo" "$branch" "$new_sha" "$github_token"
    build_preview_closure "$config_file" "$new_sha" "$admin_ssh_key"

    # Determine whether the NixOS closure changed
    local old_toplevel="" new_toplevel=""
    new_toplevel=$(cat "$CLOSURE_CACHE_DIR/${new_sha}.toplevel")

    if [[ -n "$old_sha" ]] && [[ -f "$CLOSURE_CACHE_DIR/${old_sha}.toplevel" ]]; then
        old_toplevel=$(cat "$CLOSURE_CACHE_DIR/${old_sha}.toplevel")
    fi

    if [[ -n "$old_toplevel" ]] && [[ "$old_toplevel" == "$new_toplevel" ]]; then
        # ── CODE-ONLY UPDATE (fast path) ──────────────────────────────────
        info "NixOS closure unchanged — doing code-only update"

        # The code goes in through the running container, so wake it first.
        # Its services restart below, so don't wait for the app.
        if is_asleep "$slug"; then
            info "Preview '$slug' is asleep; waking it for the update."
            wake_preview "$slug" nowait || fatal "Failed to wake '$slug' for the update."
        fi

        # Send the new commits in; setup fetches them on its rebuild.
        sync_code "$slug" "$repo" "$branch" "$new_sha" "$old_sha" \
            || fatal "Failed to sync code into '$slug'."

        # Signal the setup service to do a full rebuild
        container_run "$slug" -- su -s /bin/sh preview -c "touch /tmp/force-rebuild" \
            || fatal "Failed to signal a rebuild in '$slug'."

        local SETUP_SERVICE
        local -a APP_SERVICES
        read_service_names "$slug"
        container_run "$slug" -- systemctl restart -- "$SETUP_SERVICE" "${APP_SERVICES[@]}" \
            || fatal "Failed to restart services in '$slug'."

        # Record the commit only now, so a failed update is retried by the next one.
        echo "$new_sha" > "$sha_file"
        mark_active "$slug"

        success "Preview '$slug' is rebuilding (code-only). Check progress with: preview logs $slug --follow"
    else
        # ── CLOSURE CHANGED — full container rebuild ──────────────────────
        info "NixOS closure changed — rebuilding container"

        # The new meta is validated in the store, and only replaces the old one
        # once the old container is stopped: if it won't stop, the preview
        # keeps running with its own meta.
        local new_meta_store
        new_meta_store=$(cat "$CLOSURE_CACHE_DIR/${new_sha}.meta-path")
        local meta_file="$PREVIEW_DIR/${slug}.meta"
        local old_meta_file="${meta_file}.old"

        # Validate required meta fields
        for field in setupService appServices database routes; do
            if ! jq -e ".${field}" "$new_meta_store" >/dev/null 2>&1; then
                fatal "preview-config.nix is missing required meta field: ${field}"
            fi
        done

        local new_db_mode old_db_mode
        new_db_mode=$(jq -r '.database' "$new_meta_store")
        old_db_mode="none"
        if [[ -f "$meta_file" ]]; then
            old_db_mode=$(jq -r '.database' "$meta_file")
        fi

        # Stop + destroy old container
        stop_container "$slug" || fatal "Container '$slug' won't stop (see above); not rebuilding it."
        cp "$new_meta_store" "$meta_file"
        nixos-container destroy "$slug"
        # Clean up stale veth interface if the kernel didn't remove it
        ip link delete "ve-${slug}" 2>/dev/null || true

        # systemd needs to forget the old unit files after destroy
        systemctl daemon-reload

        # Handle DB mode transitions
        if [[ "$old_db_mode" == "host" ]]; then
            drop_db "$slug"
        fi

        local db_pass=""
        if [[ "$new_db_mode" == "host" ]]; then
            db_pass=$(create_db "$slug")
        fi

        # Create new container reusing existing IPs
        nixos-container create "$slug" \
            --system-path "$new_toplevel" \
            --host-address "$host_ip" \
            --local-address "$local_ip"

        # systemd needs to pick up the new container unit files before start
        systemctl daemon-reload

        write_env_files "$slug" "$repo" "$branch" "$domain" "$host_ip" "$new_db_mode" "$db_pass" "$meta_file"

        # Start the container
        start_container "$slug" || fatal "Couldn't start container '$slug' (see above)."

        # Fresh rootfs: send the full history in before setup runs, then start
        # services.
        local services_started=1
        if ! sync_code "$slug" "$repo" "$branch" "$new_sha"; then
            services_started=0
        elif ! start_container_services "$slug" "$meta_file"; then
            services_started=0
        fi

        # Rewrite Caddy config from new meta. The new container is running, so
        # a preview that was asleep is awake now.
        rm -f "$SLEEP_DIR/$slug"
        mark_active "$slug"
        write_caddy_config "$slug" "$local_ip" "$domain" "$meta_file"

        # Clean up
        rm -f "$old_meta_file"

        if [[ $services_started -eq 0 ]]; then
            fatal "Preview '$slug' was rebuilt, but couldn't be started (see above)."
        fi

        # Record the commit only now, so a failed update is retried by the next one.
        echo "$new_sha" > "$sha_file"

        success "Preview '$slug' rebuilt with new config. Check progress with: preview logs $slug --follow"
    fi
}

# Stops the container and starts it again with its services, clearing a stale
# systemd-machined registration on the way (see "Container lifecycle").
cmd_restart() {
    local slug="${1:-}"
    if [[ -z "$slug" ]]; then
        fatal "Usage: preview restart <slug>"
    fi

    ensure_root
    ensure_dirs
    load_secrets
    lock_slug "$slug"

    if [[ ! -f "$PREVIEW_DIR/$slug" ]]; then
        fatal "Preview '$slug' not found."
    fi
    local meta_file="$PREVIEW_DIR/${slug}.meta"
    if [[ ! -f "$meta_file" ]]; then
        fatal "Preview '$slug' has no ${meta_file}; recreate it with 'preview destroy' and 'preview create'."
    fi

    info "Restarting preview '$slug'..."
    stop_container "$slug" || fatal "Container '$slug' won't stop (see above)."
    if is_asleep "$slug"; then
        # Wake it, so Caddy routes it to the app again and it's no longer marked asleep.
        wake_preview "$slug" nowait || fatal "Couldn't start '$slug' (see above)."
    else
        start_container "$slug" || fatal "Couldn't start container '$slug' (see above)."
        start_container_services "$slug" "$meta_file" ||
            fatal "Container '$slug' started, but its services couldn't be (see above)."
    fi
    success "Preview '$slug' restarted. Check progress with: preview logs $slug --follow"
}

# Prints the slug of every preview (one per tracking file).
list_slugs() {
    local f name
    for f in "$PREVIEW_DIR"/*; do
        [[ -f "$f" ]] || continue
        name=$(basename "$f")
        # Skip hidden files and metadata files
        [[ "$name" == .* ]]         && continue
        [[ "$name" == *.type ]]     && continue
        [[ "$name" == *.meta ]]     && continue
        [[ "$name" == *.meta.old ]] && continue
        [[ "$name" == *.sha ]]      && continue
        echo "$name"
    done
}

cmd_scrub_tokens() {
    ensure_root

    local slug repo _slot _host_ip _local_ip _branch failed=0 total=0 busy=0 rc
    while IFS= read -r slug; do
        # Destroyed (or still being created) since it was listed.
        if ! read -r _slot _host_ip _local_ip repo _branch 2>/dev/null < "$PREVIEW_DIR/$slug" ||
            [[ -z "$repo" ]]; then
            continue
        fi
        total=$((total + 1))
        # Under the preview's lock, so a create/update can't start or swap the
        # container mid-scrub. A subshell scopes the lock to this preview.
        rc=0
        ( lock_slug "$slug" nowait || exit 3; scrub_preview "$slug" "$repo" ) || rc=$?
        if [[ $rc -eq 3 ]]; then
            # Being created or updated; update scrubs before anything else.
            info "Skipping '$slug': another operation on it is running."
            busy=$((busy + 1))
        elif [[ $rc -ne 0 ]]; then
            warn "Could not fully scrub '$slug'."
            failed=$((failed + 1))
        fi
    done < <(list_slugs)

    if [[ $failed -gt 0 ]]; then
        fatal "Scrubbed $((total - failed)) of $total previews; $failed failed (see warnings above)."
    fi
    local note=""
    [[ $busy -gt 0 ]] && note=" ($busy skipped: being created or updated)"
    success "Scrubbed GitHub tokens from $((total - busy)) previews${note}."
}

cmd_list() {
    ensure_dirs
    load_secrets

    local domain="${PREVIEW_DOMAIN:-preview.example.com}"
    local found=0 name f
    echo -e "${BOLD}SLUG                STATUS          BRANCH                          URL${NC}"

    while IFS= read -r name; do
        f="$PREVIEW_DIR/$name"
        found=1
        read -r _slot _host_ip _local_ip _repo branch < "$f"

        local status
        if is_asleep "$name"; then
            status="${CYAN}sleeping${NC}"
        elif nixos-container status "$name" 2>/dev/null | grep -q "up"; then
            status="${GREEN}running${NC}"
        else
            status="${YELLOW}stopped${NC}"
        fi

        local url="https://${name}.${domain}"
        printf "%-19s %-23b %-31s %s\n" "$name" "$status" "$branch" "$url"
    done < <(list_slugs)

    if [[ $found -eq 0 ]]; then
        echo -e "  ${CYAN}(no previews)${NC}"
    fi
}

cmd_logs() {
    local slug="${1:-}"
    if [[ -z "$slug" ]]; then
        fatal "Usage: preview logs <slug> [--follow]"
    fi
    shift

    local -a follow_args=()
    if [[ "${1:-}" == "--follow" ]] || [[ "${1:-}" == "-f" ]]; then
        follow_args=(-f)
    fi

    ensure_root

    if [[ ! -f "$PREVIEW_DIR/$slug" ]]; then
        fatal "Preview '$slug' not found."
    fi

    local SETUP_SERVICE
    local -a APP_SERVICES
    read_service_names "$slug"

    local -a units=("-u" "$SETUP_SERVICE")
    for svc in "${APP_SERVICES[@]}"; do
        units+=("-u" "$svc")
    done

    container_run "$slug" -- journalctl "${units[@]}" --no-pager "${follow_args[@]}"
}

cmd_help() {
    echo -e "${BOLD}Usage:${NC} preview <command> [args]"
    echo ""
    echo -e "${BOLD}Commands:${NC}"
    echo "  create <owner/repo> <branch> [--slug <slug>]    Deploy a branch as a preview"
    echo "  destroy <slug>                                   Remove a preview deployment"
    echo "  update <slug>                                    Pull latest code and rebuild"
    echo "  restart <slug>                                   Restart a preview's container and services"
    echo "  list                                             List all preview deployments"
    echo "  logs <slug> [--follow]                           View preview build/app logs"
    echo "  build <owner/repo> <branch>                      Pre-build the preview closure"
    echo "  sleep <slug>                                     Stop a preview until its next request"
    echo "  wake <slug>                                      Start a sleeping preview"
    echo "  sleep-idle                                       Sleep previews idle for the dashboard's timeout"
    echo "  scrub-tokens                                     Remove GitHub tokens older versions left in previews"
    echo "  help                                             Show this help"
    echo ""
    echo -e "${BOLD}How it works:${NC}"
    echo "  Each repo ships a preview-config.nix at its root. tekton fetches it from"
    echo "  GitHub, builds a NixOS container closure from it (cached by commit SHA),"
    echo "  and runs the container. No repo-specific knowledge lives in tekton."
    echo "  The host fetches the code with a GitHub App token and sends it into the"
    echo "  container; the container is never given a GitHub credential."
    echo ""
    echo -e "${BOLD}Examples:${NC}"
    echo "  preview build myorg/myapp feature-branch"
    echo "  preview create myorg/myapp feature-branch"
    echo "  preview create myorg/myapp feature-branch --slug myapp-pr-42"
    echo "  preview logs myapp-pr-42 --follow"
    echo "  preview update myapp-pr-42"
    echo "  preview destroy myapp-pr-42"
}

# -- Main ---------------------------------------------------------------------
# GitHub access goes through the webhook's App token, never a caller's token,
# so keep any out of reach of everything this script runs.
unset GITHUB_TOKEN
# Host git reads repos an agent controls, as root: keep system and user git
# config (helpers, hooks paths, includes) out of it.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null

command="${1:-help}"
shift || true

case "$command" in
    create)  cmd_create "$@" ;;
    destroy) cmd_destroy "$@" ;;
    update)  cmd_update "$@" ;;
    restart) cmd_restart "$@" ;;
    list)    cmd_list ;;
    logs)    cmd_logs "$@" ;;
    build)   cmd_build "$@" ;;
    scrub-tokens) cmd_scrub_tokens ;;
    sleep)   cmd_sleep "$@" ;;
    wake)    cmd_wake "$@" ;;
    sleep-idle) cmd_sleep_idle ;;
    help|--help|-h) cmd_help ;;
    *)       fatal "Unknown command: $command. Run 'preview help' for usage." ;;
esac
