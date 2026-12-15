#!/usr/bin/env bash
# =============================================================================
# Deploy script — builds and deploys everything on the server
#
# Usage:
#   ./deploy.sh <server-ip>                    # Deploy everything
#   ./deploy.sh <server-ip> dashboard          # Dashboard only (backend + frontend)
#   ./deploy.sh <server-ip> webhook            # Preview webhook only
#   ./deploy.sh <server-ip> nix                # NixOS configs only (build, diff, switch)
#
# Switching NixOS asks for confirmation; without a terminal it needs DEPLOY_YES=1.
#   ./deploy.sh <server-ip> nix-agents         # NixOS configs + rebuild agent closure
#   ./deploy.sh <server-ip> nix-previews       # NixOS configs + rebuild preview closures
#
# The server keeps a git clone at /opt/src/. This script pushes the current
# branch, pulls on the server, builds with nix-shell, and restarts services.
# =============================================================================

set -euo pipefail

RED='\033[0;31m'
GREEN='\033[0;32m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m'

info()    { echo -e "${CYAN}[INFO]${NC} $*"; }
success() { echo -e "${GREEN}[OK]${NC} $*"; }
error()   { echo -e "${RED}[ERROR]${NC} $*" >&2; exit 1; }

# Catch any unexpected exit and print a clear failure message
trap 'if [ $? -ne 0 ]; then echo -e "\n${RED}${BOLD}✗ Deploy FAILED${NC} — check the output above for errors."; fi' EXIT

SERVER="${1:-}"
COMPONENT="${2:-all}"

if [[ -z "$SERVER" ]]; then
    echo "Usage: ./deploy.sh <server-ip> [component]"
    echo ""
    echo "Components:"
    echo "  all           Deploy everything (default)"
    echo "  dashboard     Dashboard backend + frontend"
    echo "  webhook       Preview webhook"
    echo "  nix           NixOS configs (build, show the diff, nixos-rebuild switch)"
    echo "  nix-agents    NixOS configs + rebuild agent closure"
    echo "  nix-previews  NixOS configs + rebuild all preview closures"
    exit 1
fi

SSH="ssh root@${SERVER}"
REMOTE_SRC="/opt/src"
CURRENT_BRANCH=$(git rev-parse --abbrev-ref HEAD)

# ── Ensure the repo clone exists on the server ──────────────────────────────

setup_repo() {
    info "Ensuring repo clone exists at ${REMOTE_SRC}..."
    $SSH "
        if [ ! -d ${REMOTE_SRC}/.git ]; then
            echo 'Cloning repo for the first time...'
            mkdir -p ${REMOTE_SRC}
            git clone $(git remote get-url origin) ${REMOTE_SRC}
        fi
    "
}

# ── Push current branch and pull on server ──────────────────────────────────

sync_code() {
    info "Pushing branch '${CURRENT_BRANCH}' and pulling on server..."
    git push origin "${CURRENT_BRANCH}" 2>/dev/null || true
    $SSH "cd ${REMOTE_SRC} && git fetch origin && git checkout ${CURRENT_BRANCH} && git reset --hard origin/${CURRENT_BRANCH}"
}

# ── GitHub App preflight ────────────────────────────────────────────────────
# The preview webhook refuses to start with a leftover PAT or without the App
# config, so check before installing anything. Only names, paths and modes are
# inspected and printed; never values.

preflight_github_app() {
    info "Checking GitHub App configuration on the server..."
    local problems rc=0
    problems=$($SSH 'bash -s' <<'REMOTE'
key_file=/var/secrets/github-app.pem
fail=0
if [ -f /var/secrets/preview.env ] &&
    grep -Eq '^[[:space:]]*(export[[:space:]]+)?GITHUB_TOKEN=' /var/secrets/preview.env; then
    echo "  - /var/secrets/preview.env still sets GITHUB_TOKEN (the old PAT)"
    fail=1
fi
# The preview webhook and the dashboard both mint tokens from the App.
for env_file in /var/secrets/preview.env /var/secrets/dashboard.env; do
    if [ ! -f "$env_file" ]; then
        echo "  - $env_file is missing"
        fail=1
        continue
    fi
    for v in GITHUB_APP_ID GITHUB_APP_INSTALLATION_ID GITHUB_APP_PRIVATE_KEY_PATH; do
        if ! grep -Eq "^[[:space:]]*(export[[:space:]]+)?${v}=.+" "$env_file"; then
            echo "  - $env_file does not set $v"
            fail=1
        fi
    done
    # Only when it's set; a missing variable was already reported above.
    if grep -Eq "^[[:space:]]*(export[[:space:]]+)?GITHUB_APP_PRIVATE_KEY_PATH=.+" "$env_file" &&
        ! grep -Eq "^[[:space:]]*(export[[:space:]]+)?GITHUB_APP_PRIVATE_KEY_PATH=['\"]?${key_file}['\"]?[[:space:]]*$" "$env_file"; then
        echo "  - GITHUB_APP_PRIVATE_KEY_PATH in $env_file is not $key_file"
        fail=1
    fi
done
if [ ! -f "$key_file" ]; then
    echo "  - $key_file is missing"
    fail=1
else
    owner_mode=$(stat -c '%U:%G %a' "$key_file")
    if [ "$owner_mode" != "root:root 400" ]; then
        echo "  - $key_file is $owner_mode, expected root:root 400"
        fail=1
    fi
fi
exit "$fail"
REMOTE
) || rc=$?

    if [[ $rc -eq 0 ]]; then
        success "GitHub App configuration looks right."
        return
    fi
    if [[ $rc -ne 1 ]]; then
        error "Could not run the GitHub App preflight on ${SERVER} (exit ${rc})."
    fi
    echo -e "${RED}${BOLD}GitHub App preflight failed:${NC}" >&2
    echo "$problems" >&2
    cat >&2 <<'EOF'

The preview webhook and the dashboard authenticate as a GitHub App; PAT support was removed.
Migrate before deploying (details: docs/deployment-guide.md, "Migrating from a PAT" and
"Moving task commits to the GitHub App"):
  1. Register a private GitHub App on the org, with Contents and Pull requests set to
     Read and write, and install it on the preview and task repos.
  2. Copy its private key to /var/secrets/github-app.pem, then:
       chown root:root /var/secrets/github-app.pem && chmod 0400 /var/secrets/github-app.pem
  3. In /var/secrets/preview.env, delete any GITHUB_TOKEN line. In both
     /var/secrets/preview.env and /var/secrets/dashboard.env, add:
       GITHUB_APP_ID=<app id>
       GITHUB_APP_INSTALLATION_ID=<installation id>
       GITHUB_APP_PRIVATE_KEY_PATH=/var/secrets/github-app.pem
  4. Re-run this deploy, check a preview and a task, then revoke any PAT on GitHub.
EOF
    error "Nothing was deployed."
}

# ── Dashboard (Rust backend + React frontend) ──────────────────────────────

deploy_dashboard() {
    info "Ensuring PostgreSQL dashboard database exists..."
    $SSH "
        sudo -u postgres psql -tc \"SELECT 1 FROM pg_roles WHERE rolname='dashboard'\" | grep -q 1 || \
            sudo -u postgres psql -c \"CREATE USER dashboard;\"
        sudo -u postgres psql -tc \"SELECT 1 FROM pg_database WHERE datname='dashboard'\" | grep -q 1 || \
            sudo -u postgres psql -c \"CREATE DATABASE dashboard OWNER dashboard;\"
    "

    info "Updating DATABASE_URL in dashboard.env if needed..."
    $SSH "
        if grep -q 'sqlite:' /var/secrets/dashboard.env 2>/dev/null; then
            sed -i 's|DATABASE_URL=sqlite:.*|DATABASE_URL=postgresql:///dashboard?host=/run/postgresql\&user=dashboard|' /var/secrets/dashboard.env
            echo 'Migrated DATABASE_URL from SQLite to PostgreSQL.'
        fi
    "

    info "Building dashboard frontend..."
    $SSH "
        cd ${REMOTE_SRC}/dashboard/frontend && \
        nix-shell -p nodejs_22 --run 'npm ci && npm run build'
    "

    info "Building dashboard backend..."
    $SSH "
        cd ${REMOTE_SRC}/dashboard/backend && \
        nix-shell -p rustc cargo gcc pkg-config --run 'cargo build --release'
    "

    info "Deploying dashboard..."
    $SSH "
        rm -rf /opt/dashboard/static.new && \
        cp -r ${REMOTE_SRC}/dashboard/frontend/dist /opt/dashboard/static.new && \
        systemctl stop dashboard && \
        rm -rf /opt/dashboard/static.old && \
        mv /opt/dashboard/static /opt/dashboard/static.old 2>/dev/null || true && \
        mv /opt/dashboard/static.new /opt/dashboard/static && \
        cp ${REMOTE_SRC}/dashboard/backend/target/release/dashboard /opt/dashboard/dashboard && \
        rm -rf /opt/dashboard/static.old && \
        systemctl start dashboard
    "
    success "Dashboard deployed."
}

# ── Preview webhook ─────────────────────────────────────────────────────────

deploy_webhook() {
    info "Building and deploying preview webhook..."
    $SSH "
        rm -rf /opt/preview-webhook/src && \
        cp -r ${REMOTE_SRC}/server-config/preview-webhook/src /opt/preview-webhook/src && \
        cp ${REMOTE_SRC}/server-config/preview-webhook/package*.json /opt/preview-webhook/ && \
        cp ${REMOTE_SRC}/server-config/preview-webhook/tsconfig.json /opt/preview-webhook/ && \
        cd /opt/preview-webhook && \
        nix-shell -p nodejs_22 --run 'npm ci && npm run build' && \
        systemctl restart preview-webhook
    "
    success "Preview webhook deployed."
}

# ── NixOS configs ───────────────────────────────────────────────────────────

# Runs on the server as `bash -s -- <mode> <args>`. KEY=value lines on stdout are
# for deploy.sh; everything else goes to stderr. Staging never touches
# /etc/nixos: it builds from a copy, so an interrupted deploy leaves the server
# as it was.
#   stage <src>              copy /etc/nixos to a staging dir, put the new
#                            files there, build, diff against /etc/nixos
#   switch <stage> <system>  install the staged files and activate exactly the
#                            staged build; exits 3 if the new system went live
#                            but some units failed
#   install <stage> <system> install the staged files without switching, when
#                            the system is the one already running but files
#                            only the agent closure or the scripts read changed
#   discard <stage>          drop a staging dir that won't be switched to
NIX_REMOTE=$(cat <<'REMOTE'
set -euo pipefail
mode=$1
# Every file a deploy may change (flake.lock is written by the first build when
# it's missing). host.nix and agent-config.nix are per server and never copied.
files=(configuration.nix flake.nix flake.lock nixbld-firewall.nix agent.sh preview.sh)
deployed=(configuration.nix flake.nix nixbld-firewall.nix agent.sh preview.sh)
profile=/nix/var/nix/profiles/system

case $mode in
stage)
    src=$2
    mkdir -p /run/tekton-deploy
    # Staging dirs left by interrupted deploys hold a GC root; /run is cleared
    # on boot, and anything a day old is dropped here.
    find /run/tekton-deploy -maxdepth 1 -name 'stage-*' -mmin +1440 -exec rm -rf {} + 2>/dev/null || true
    stage=$(mktemp -d /run/tekton-deploy/stage-XXXXXX)
    trap 'echo "Staging failed; nothing was changed." >&2; rm -rf "$stage" "$stage.system"' ERR
    cp -a /etc/nixos/. "$stage/"
    if [ ! -e "$stage/flake.lock" ]; then
        echo "WARNING: /etc/nixos/flake.lock is missing, so this build pins whatever nixos-unstable is today." >&2
    fi
    for f in "${deployed[@]}"; do cp "$src/server-config/$f" "$stage/$f"; done
    nix build --out-link "$stage.system" "$stage#nixosConfigurations.nixos-server.config.system.build.toplevel"
    new=$(readlink -f "$stage.system")
    cur=$(readlink -f /run/current-system)
    trap - ERR
    echo "STAGE=$stage"
    echo "SYSTEM=$new"
    echo "CURRENT=$cur"
    if [ "$new" = "$cur" ]; then
        echo "The built system is the one already running." >&2
    else
        echo "Package changes from the running system (nix store diff-closures):" >&2
        nix store diff-closures "$cur" "$new" >&2 || echo "(diff-closures failed)" >&2
        # diff-closures shows packages, not settings (firewall, pg_hba, SSH):
        # show what changed in the deployed config files too.
        echo "Changes to the deployed config files:" >&2
        for f in configuration.nix flake.nix nixbld-firewall.nix; do
            old="/etc/nixos/$f"
            [ -e "$old" ] || old=/dev/null
            diff -u --label "old $f" --label "new $f" "$old" "$stage/$f" >&2 || true
        done
        for f in agent.sh preview.sh; do
            if [ ! -e "/etc/nixos/$f" ] || ! cmp -s "/etc/nixos/$f" "$stage/$f"; then
                echo "$f changed ($(diff "/etc/nixos/$f" "$stage/$f" 2>/dev/null | grep -c '^[<>]') lines differ)." >&2
            fi
        done
    fi
    ;;
switch|install)
    stage=$2 system=$3
    if [ "$(readlink -f "$stage.system")" != "$system" ]; then
        echo "The staged build at $stage is not $system; nothing was switched." >&2
        exit 1
    fi
    if [ "$mode" = install ]; then
        changed=0
        for f in "${files[@]}"; do
            if [ -e "$stage/$f" ] && ! cmp -s "$stage/$f" "/etc/nixos/$f"; then changed=1; fi
        done
        if [ "$changed" = 0 ]; then
            rm -rf "$stage" "$stage.system"
            echo "The files in /etc/nixos are already these." >&2
            exit 0
        fi
    fi
    # The build used a copy of /etc/nixos. If a file this deploy doesn't
    # replace (host.nix, say) changed since, the files on disk would no longer
    # describe the system being activated.
    excludes=()
    for f in "${files[@]}"; do excludes+=(--exclude="$f"); done
    if ! diff -rq --no-dereference "${excludes[@]}" /etc/nixos "$stage" >&2; then
        echo "/etc/nixos changed since the build (above); nothing was switched. Deploy again." >&2
        rm -rf "$stage" "$stage.system"
        exit 1
    fi
    # Outside /etc/nixos: the flake copies that whole directory into the store.
    mkdir -p /var/backups/nixos
    backup=$(mktemp -d "/var/backups/nixos/$(date -u +%Y%m%dT%H%M%SZ)-XXXX")
    for f in "${files[@]}"; do
        if [ -e "/etc/nixos/$f" ]; then cp -a "/etc/nixos/$f" "$backup/$f"; fi
    done
    echo "Backed up the current files to $backup." >&2
    restore() {
        local f
        for f in "${files[@]}"; do
            if [ -e "$backup/$f" ]; then cp -a "$backup/$f" "/etc/nixos/$f"; else rm -f "/etc/nixos/$f"; fi
        done
        echo "Restored /etc/nixos from $backup." >&2
    }
    trap 'echo "Installing the new files failed; nothing was switched." >&2; restore' ERR
    for f in "${files[@]}"; do
        if [ -e "$stage/$f" ]; then cp -a "$stage/$f" "/etc/nixos/$f"; fi
    done
    if [ "$mode" = install ]; then
        trap - ERR
        rm -rf "$stage" "$stage.system"
        echo "Installed the new files in /etc/nixos; the running system is unchanged." >&2
        exit 0
    fi
    nix-env -p "$profile" --set "$system"
    trap - ERR
    # What nixos-rebuild switch does after building: run the switch in its own
    # unit so a dropped SSH session can't kill it halfway. Its stdin is this
    # script's, which bash is still reading.
    rc=0
    systemd-run -E LOCALE_ARCHIVE --collect --no-ask-password --pipe --quiet \
        --service-type=exec --unit=tekton-deploy-switch --wait \
        "$system/bin/switch-to-configuration" switch </dev/null || rc=$?
    rm -rf "$stage" "$stage.system"
    # switch-to-configuration also fails when the new system is active but a
    # unit failed to start or reload; rolling back is the wrong advice then.
    if [ "$(readlink -f /run/current-system)" = "$system" ]; then
        if [ "$rc" -ne 0 ]; then
            echo "The new system is active, but switch-to-configuration exited $rc: some units failed to start or reload (see above). Check them with: systemctl --failed" >&2
            exit 3
        fi
    else
        echo "The switch failed and the new system is not active (switch-to-configuration exited $rc), but it is now the default boot generation. The previous files are in $backup; to roll back:" >&2
        echo "  cp -a $(printf %q "$backup")/. /etc/nixos/ && nixos-rebuild switch --rollback" >&2
        exit 1
    fi
    ;;
discard)
    rm -rf "$2" "$2.system"
    ;;
esac
REMOTE
)

# Each argument is quoted for the remote shell, which parses the command line.
nix_remote() {
    local args
    args=$(printf '%q ' "$@")
    $SSH "bash -s -- ${args}" <<<"$NIX_REMOTE"
}

# Servers that haven't moved to host.nix (docs/deployment-guide.md, "Moving a
# server to host.nix") keep their hand-maintained configuration.nix.
deploy_nix_legacy() {
    info "WARNING: /etc/nixos/host.nix is missing, so configuration.nix is not deployed. Move this server to host.nix: see \"Moving a server to host.nix\" in docs/deployment-guide.md."
    # preview-config.nix and *-preview-config.nix are repo-side templates, not deployed to the server
    $SSH "
        cd ${REMOTE_SRC}/server-config && \
        for f in agent.sh preview.sh flake.nix nixbld-firewall.nix; do
            if [ -f \"\$f\" ]; then
                cp \"\$f\" /etc/nixos/\"\$f\"
            fi
        done && \
        cd /etc/nixos && nixos-rebuild switch
    "
}

deploy_nix_staged() {
    local staged stage system current answer
    info "Building the new NixOS system before switching..."
    staged=$(nix_remote stage "${REMOTE_SRC}") || error "NixOS build failed; nothing on the server was changed."
    stage=$(sed -n 's/^STAGE=//p' <<<"$staged")
    system=$(sed -n 's/^SYSTEM=//p' <<<"$staged")
    current=$(sed -n 's/^CURRENT=//p' <<<"$staged")
    # They go back into remote commands, so accept only the shapes stage prints.
    local stage_re='^/run/tekton-deploy/stage-[A-Za-z0-9]+$'
    local store_re='^/nix/store/[a-z0-9]{32}-[A-Za-z0-9._+-]+$'
    if ! [[ "$stage" =~ $stage_re && "$system" =~ $store_re && "$current" =~ $store_re ]]; then
        if [[ "$stage" =~ $stage_re ]]; then nix_remote discard "$stage" || true; fi
        error "Could not read the staged build's paths from the server; nothing was switched."
    fi

    if [[ "$system" == "$current" ]]; then
        # The agent closure and the scripts read flake.nix, flake.lock, agent.sh and
        # preview.sh from /etc/nixos, so a change only they see must still land there.
        nix_remote install "$stage" "$system" || error "Installing the new files failed; nothing on the server was changed."
        success "NixOS system unchanged; nothing to switch."
        return
    fi
    if [[ -t 0 ]]; then
        echo -en "${BOLD}Switch ${SERVER} to this system? [y/N]${NC} "
        # EOF (Ctrl-D) counts as no.
        read -r answer || { answer=; echo; }
        if [[ ! "$answer" =~ ^[Yy]$ ]]; then
            nix_remote discard "$stage"
            error "Not switched; nothing on the server was changed."
        fi
    elif [[ "${DEPLOY_YES:-}" != 1 ]]; then
        # Without a terminal nobody saw the changes above, so switching needs an explicit yes.
        nix_remote discard "$stage"
        error "Not switched: no terminal to confirm on, and DEPLOY_YES=1 isn't set. Review the changes above and rerun with DEPLOY_YES=1 to switch without a prompt. Nothing on the server was changed."
    fi
    local rc=0
    nix_remote switch "$stage" "$system" || rc=$?
    case $rc in
        0) ;;
        3) info "WARNING: switched to the new system, but some units failed to start or reload. Check them on the server with: systemctl --failed" ;;
        *) error "NixOS switch failed (see the server's output above)." ;;
    esac
}

deploy_nix() {
    info "Deploying NixOS configs..."
    local rc=0
    $SSH "test -e /etc/nixos/host.nix" || rc=$?
    case $rc in
        0) deploy_nix_staged ;;
        1) deploy_nix_legacy ;;
        *) error "Could not check /etc/nixos/host.nix on ${SERVER} (exit ${rc})." ;;
    esac
    success "NixOS configs deployed."
    # A server that hasn't moved to host.nix may not import nixbld-firewall.nix
    # yet; preview.sh refuses to build until the chain is up.
    if ! $SSH "iptables -w -C OUTPUT -m owner --gid-owner nixbld -j tekton-nixbld && { [ ! -s /proc/net/if_inet6 ] || ip6tables -w -C OUTPUT -m owner --gid-owner nixbld -j tekton-nixbld; }" 2>/dev/null; then
        info "WARNING: the tekton-nixbld firewall chain is missing, so previews won't build. /etc/nixos/configuration.nix must import ./nixbld-firewall.nix: see \"Upgrading an existing server\" under \"Isolating preview builds\" in docs/deployment-guide.md."
    fi
    # Previews made by older versions kept a GitHub token inside the container.
    if $SSH "preview scrub-tokens"; then
        success "Removed the GitHub tokens older versions left in previews (/etc/preview-token, app git remote). Copies elsewhere are not covered: revoke exposed user tokens (#188)."
    else
        info "WARNING: some previews still hold GitHub tokens; rerun 'preview scrub-tokens' on the server."
    fi
}

deploy_nix_agents() {
    deploy_nix
    info "Rebuilding agent closure..."
    $SSH "agent build"
    success "Agent closure rebuilt."
}

deploy_nix_previews() {
    deploy_nix
    info "Preview closures are built on demand per-repo — nothing to pre-build."
    info "Run 'preview build <owner/repo> <branch>' on the server to pre-warm a specific closure."
}

# ── Main ────────────────────────────────────────────────────────────────────

setup_repo
sync_code
preflight_github_app

case "$COMPONENT" in
    all)
        deploy_nix
        deploy_dashboard
        deploy_webhook
        ;;
    dashboard)
        deploy_dashboard
        ;;
    webhook)
        deploy_webhook
        ;;
    nix)
        deploy_nix
        ;;
    nix-agents)
        deploy_nix_agents
        ;;
    nix-previews)
        deploy_nix_previews
        ;;
    *)
        error "Unknown component: ${COMPONENT}"
        ;;
esac

echo ""
success "Deploy complete."
