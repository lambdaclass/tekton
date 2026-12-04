#!/usr/bin/env bash
set -euo pipefail

# =============================================================================
# Server-Side Setup Script
# =============================================================================
# Run this ON the server after NixOS is installed and the repo is cloned.
#
# Prerequisites:
#   - NixOS installed (via setup.sh)
#   - Repo cloned at /opt/src/ (done by setup.sh)
#   - Secret files uploaded to /var/secrets/ (done by setup.sh):
#     - cloudflare-origin.pem, cloudflare-origin-key.pem
#     - github-app.pem (GitHub App private key, root 0400)
#
# Usage:
#   cd /opt/src && ./server-setup.sh
# =============================================================================

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SERVER_CONFIG="$SCRIPT_DIR/server-config"

# Ensure common tools are on PATH (NixOS doesn't put everything in /usr/bin)
export PATH="/run/current-system/sw/bin:$PATH"

# Source env file if present
if [[ -f "$SCRIPT_DIR/setup.env" ]]; then
    source "$SCRIPT_DIR/setup.env"
fi

# -- Colors -------------------------------------------------------------------
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m'

# -- Helpers ------------------------------------------------------------------
info()    { echo -e "${BLUE}[INFO]${NC} $*"; }
success() { echo -e "${GREEN}[OK]${NC} $*"; }
warn()    { echo -e "${YELLOW}[WARN]${NC} $*"; }
error()   { echo -e "${RED}[ERROR]${NC} $*" >&2; }
fatal()   { error "$@"; exit 1; }
header()  { echo -e "\n${BOLD}${CYAN}=== $* ===${NC}\n"; }

confirm() {
    local prompt="${1:-Continue?}"
    echo -en "${YELLOW}${prompt} [y/N]${NC} "
    read -r answer
    [[ "$answer" =~ ^[Yy]$ ]]
}

prompt() {
    local var_name="$1"
    local prompt_text="$2"
    local default="${3:-}"
    local value

    # If variable is already set (from env), use it and skip prompt
    local current="${!var_name:-}"
    if [[ -n "$current" ]]; then
        echo -e "${BOLD}${prompt_text}${NC}: ${GREEN}${current}${NC} (from env)"
        return
    fi

    if [[ -n "$default" ]]; then
        echo -ne "${BOLD}${prompt_text}${NC} [${default}]: "
        read -r value
        value="${value:-$default}"
    else
        echo -ne "${BOLD}${prompt_text}${NC}: "
        read -r value
        while [[ -z "$value" ]]; do
            echo -ne "${RED}Required.${NC} ${BOLD}${prompt_text}${NC}: "
            read -r value
        done
    fi
    eval "$var_name='$value'"
}

prompt_secret() {
    local var_name="$1"
    local prompt_text="$2"
    local value

    # If variable is already set (from env), use it and skip prompt
    local current="${!var_name:-}"
    if [[ -n "$current" ]]; then
        echo -e "${BOLD}${prompt_text}${NC}: ${GREEN}****${current: -4}${NC} (from env)"
        return
    fi

    echo -ne "${BOLD}${prompt_text}${NC}: "
    read -rs value
    echo
    while [[ -z "$value" ]]; do
        echo -ne "${RED}Required.${NC} ${BOLD}${prompt_text}${NC}: "
        read -rs value
        echo
    done
    eval "$var_name='$value'"
}

# =============================================================================
echo ""
echo -e "${BOLD}${CYAN}"
echo "  ╔══════════════════════════════════════════════════════════╗"
echo "  ║   Server Setup for Claude Code Agents                   ║"
echo "  ║   Run this on the NixOS server                          ║"
echo "  ╚══════════════════════════════════════════════════════════╝"
echo -e "${NC}"

# Verify we're running on the server
if [[ ! -d /etc/nixos ]]; then
    fatal "This script must be run on the NixOS server (no /etc/nixos found)."
fi

if [[ ! -d "$SERVER_CONFIG" ]]; then
    fatal "Cannot find server-config/ at $SERVER_CONFIG. Are you running from the repo root?"
fi

# =============================================================================
# Step 1: Collect configuration
# =============================================================================
header "Step 1: Configuration"

echo -e "${BOLD}--- Domain ---${NC}"
prompt DOMAIN "Preview domain (e.g., yourdomain.com)"
echo ""

echo -e "${BOLD}--- GitHub OAuth App ---${NC}"
echo "Create at: GitHub > Settings > Developer settings > OAuth Apps > New OAuth App"
echo "Homepage URL:          https://dashboard.${DOMAIN}"
echo "Authorization callback URL: https://dashboard.${DOMAIN}/api/auth/callback"
echo ""
prompt GITHUB_CLIENT_ID "GitHub OAuth App Client ID"
prompt_secret GITHUB_CLIENT_SECRET "GitHub OAuth App Client Secret"
prompt GITHUB_ORG "GitHub organization (users must be members to login)"
echo ""

echo -e "${BOLD}--- Webhook Secret ---${NC}"
if [[ -n "${GITHUB_WEBHOOK_SECRET:-}" ]]; then
    success "Webhook secret set (from env)."
else
    echo -en "${BOLD}GitHub webhook secret (leave blank to auto-generate):${NC} "
    read -r GITHUB_WEBHOOK_SECRET
    if [[ -z "$GITHUB_WEBHOOK_SECRET" ]]; then
        GITHUB_WEBHOOK_SECRET=$(od -An -tx1 -N16 /dev/urandom | tr -d ' \n')
        success "Generated webhook secret: $GITHUB_WEBHOOK_SECRET"
        echo -e "  ${YELLOW}Save this secret — you'll need it when configuring the GitHub webhook.${NC}"
    else
        success "Webhook secret set."
    fi
fi
echo ""

echo -e "${BOLD}--- GitHub App (preview webhook) ---${NC}"
echo "The preview webhook authenticates to GitHub as a private GitHub App."
echo "See docs/deployment-guide.md, \"GitHub App\", to register and install it."
echo "App ID:          the App's settings page, General > About > App ID"
echo "Installation ID: the number at the end of the installation's settings URL"
echo "                 (github.com/organizations/<org>/settings/installations/<id>)"
echo ""
prompt GITHUB_APP_ID "GitHub App ID"
while [[ ! "$GITHUB_APP_ID" =~ ^[0-9]+$ ]]; do
    echo -ne "${RED}Must be numeric.${NC} "
    GITHUB_APP_ID=""
    prompt GITHUB_APP_ID "GitHub App ID"
done
prompt GITHUB_APP_INSTALLATION_ID "GitHub App installation ID"
while [[ ! "$GITHUB_APP_INSTALLATION_ID" =~ ^[0-9]+$ ]]; do
    echo -ne "${RED}Must be numeric.${NC} "
    GITHUB_APP_INSTALLATION_ID=""
    prompt GITHUB_APP_INSTALLATION_ID "GitHub App installation ID"
done
echo ""

echo -e "${BOLD}--- SSH Key ---${NC}"
echo "Your SSH public key for accessing agent/preview containers."
echo ""
prompt SSH_KEY "Your SSH public key (ssh-ed25519 ...)"
echo ""

echo -e "${BOLD}--- Repository Configuration ---${NC}"
echo "Restrict which repos can be deployed as previews."
echo ""
if [[ -z "${ALLOWED_REPOS+x}" ]]; then
    echo -en "${BOLD}Allowed repos (comma-separated owner/repo, leave blank for all):${NC} "
    read -r ALLOWED_REPOS
    ALLOWED_REPOS="${ALLOWED_REPOS:-}"
fi
if [[ -n "${ALLOWED_REPOS:-}" ]]; then
    success "Allowed repos: $ALLOWED_REPOS"
else
    success "All repos allowed."
fi
echo ""

# =============================================================================
# Step 2: Auto-detect hardware from live system
# =============================================================================
header "Step 2: Hardware Detection"

info "Detecting hardware from running system..."

# Server IP
SERVER_IP=$(ip -4 addr show scope global | grep -oP 'inet \K[0-9.]+' | head -1) || true
if [[ -z "$SERVER_IP" ]]; then
    fatal "Could not detect server IP address."
fi
success "Server IP: $SERVER_IP"

# Gateway
GATEWAY=$(ip route | grep default | awk '{print $3}' | head -1) || true
if [[ -z "$GATEWAY" ]]; then
    fatal "Could not detect gateway."
fi
success "Gateway: $GATEWAY"

# Interface
INTERFACE=$(ip route | grep default | awk '{print $5}' | head -1) || true
if [[ -z "$INTERFACE" ]]; then
    fatal "Could not detect network interface."
fi
success "Interface: $INTERFACE"

# Prefix length
PREFIX_LENGTH=$(ip -4 addr show dev "$INTERFACE" | grep 'inet ' | head -1 | awk '{print $2}' | cut -d/ -f2) || true
if [[ -z "$PREFIX_LENGTH" ]]; then
    warn "Could not detect prefix length, defaulting to 26"
    PREFIX_LENGTH="26"
fi
success "Prefix length: /$PREFIX_LENGTH"

# Disk devices — detect from mdstat (RAID members)
info "Detecting disk devices..."
DISK_DEVICE_0=""
DISK_DEVICE_1=""

if [[ -f /proc/mdstat ]]; then
    # Extract disk devices from RAID arrays
    local_disks=$(grep -oP '[a-z]+(?=\[\d+\])' /proc/mdstat | sort -u) || true
    if [[ -n "$local_disks" ]]; then
        disk_array=()
        while IFS= read -r disk; do
            # Strip partition number to get base device
            base=$(echo "$disk" | sed 's/[0-9]*$//')
            disk_array+=("/dev/$base")
        done <<< "$local_disks"
        # Get unique base devices
        readarray -t unique_disks < <(printf '%s\n' "${disk_array[@]}" | sort -u)
        if [[ ${#unique_disks[@]} -ge 2 ]]; then
            DISK_DEVICE_0="${unique_disks[0]}"
            DISK_DEVICE_1="${unique_disks[1]}"
        fi
    fi
fi

if [[ -z "$DISK_DEVICE_0" ]]; then
    # Fallback: detect from lsblk
    readarray -t all_disks < <(lsblk -d -n -o NAME,TYPE | awk '$2=="disk" && $1!~/^loop/ {print "/dev/" $1}')
    if [[ ${#all_disks[@]} -ge 2 ]]; then
        DISK_DEVICE_0="${all_disks[0]}"
        DISK_DEVICE_1="${all_disks[1]}"
    else
        fatal "Could not detect at least 2 disk devices."
    fi
fi
success "Disk 0: $DISK_DEVICE_0"
success "Disk 1: $DISK_DEVICE_1"

# Initrd modules — detect NVMe vs SATA
if [[ "$DISK_DEVICE_0" == /dev/nvme* ]]; then
    INITRD_MODULES='"nvme"'
    success "NVMe disks detected."
else
    INITRD_MODULES='"ahci" "sd_mod"'
    success "SATA disks detected."
fi

# Network driver
net_driver=""
if [[ -L "/sys/class/net/$INTERFACE/device/driver" ]]; then
    net_driver=$(basename "$(readlink -f "/sys/class/net/$INTERFACE/device/driver")") || true
fi
if [[ -n "$net_driver" ]]; then
    INITRD_MODULES="$INITRD_MODULES \"$net_driver\""
    success "Network driver: $net_driver"
else
    INITRD_MODULES="$INITRD_MODULES \"r8169\""
    warn "Could not detect network driver, defaulting to r8169"
fi

# =============================================================================
# Confirm
# =============================================================================
header "Summary"
echo "  Server IP:      $SERVER_IP"
echo "  Gateway:        $GATEWAY"
echo "  Interface:      $INTERFACE"
echo "  Prefix:         /$PREFIX_LENGTH"
echo "  Disk 0:         $DISK_DEVICE_0"
echo "  Disk 1:         $DISK_DEVICE_1"
echo "  Domain:         $DOMAIN"
echo "  GitHub Org:     $GITHUB_ORG"
echo "  GitHub Client:  ${GITHUB_CLIENT_ID:0:20}..."
echo "  GitHub App:     ID ${GITHUB_APP_ID}, installation ${GITHUB_APP_INSTALLATION_ID}"
echo "  Allowed repos:  ${ALLOWED_REPOS:-<all>}"
echo ""

if ! confirm "Proceed with setup?"; then
    echo "Aborted."
    exit 0
fi

# =============================================================================
# Step 3: Generate secrets
# =============================================================================
header "Step 3: Generate Secrets"

info "Generating JWT secret..."
JWT_SECRET=$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
success "JWT secret generated."

# A new key would make every stored token and secret unreadable, so a re-run
# keeps the existing one.
SECRETS_ENCRYPTION_KEY=$(sed -n 's/^SECRETS_ENCRYPTION_KEY=//p' /var/secrets/dashboard.env 2>/dev/null | tail -n 1 || true)
if [[ -n "$SECRETS_ENCRYPTION_KEY" ]]; then
    success "Keeping the existing secrets encryption key."
else
    info "Generating secrets encryption key..."
    SECRETS_ENCRYPTION_KEY=$(od -An -tx1 -N32 /dev/urandom | tr -d ' \n')
    success "Secrets encryption key generated."
fi

mkdir -p /var/secrets/claude

info "Ensuring root has an SSH key..."
if [[ ! -f /root/.ssh/id_ed25519 ]]; then
    ssh-keygen -t ed25519 -f /root/.ssh/id_ed25519 -N '' -C 'root@nixos-server'
    success "Root SSH key generated."
else
    success "Root SSH key already exists."
fi
ROOT_PUBKEY=$(cat /root/.ssh/id_ed25519.pub)

# =============================================================================
# Step 4: Write host.nix and install configs
# =============================================================================
header "Step 4: Configure NixOS"

info "Preparing configuration files..."

TMPDIR=$(mktemp -d)
trap "rm -rf $TMPDIR" EXIT

mkdir -p /var/backups/nixos
NIXOS_BACKUP=$(mktemp -d "/var/backups/nixos/$(date -u +%Y%m%dT%H%M%SZ)-setup-XXXX")
for f in configuration.nix host.nix agent-config.nix; do
    if [[ -f "/etc/nixos/$f" ]]; then
        cp -a "/etc/nixos/$f" "$NIXOS_BACKUP/$f"
    fi
done
success "Backed up the current /etc/nixos configs to $NIXOS_BACKUP."

# --- host.nix ---
# Everything per server. configuration.nix is shared and copied as is; deploys
# never touch host.nix, so hand edits there (extra root keys, Tailscale,
# firewall tweaks) survive.
WRITE_HOST_NIX=y
if [[ -f /etc/nixos/host.nix ]]; then
    warn "/etc/nixos/host.nix already exists and may hold hand edits (extra root keys, Tailscale, firewall tweaks)."
    if confirm "Replace it with freshly detected values? Hand edits are lost (the old file stays in $NIXOS_BACKUP)."; then
        WRITE_HOST_NIX=y
    else
        WRITE_HOST_NIX=n
        success "Keeping the existing /etc/nixos/host.nix."
    fi
fi

if [[ "$WRITE_HOST_NIX" == "y" ]]; then
    # Values go into Nix strings, so they must be plain.
    ipv4_re='^([0-9]{1,3}\.){3}[0-9]{1,3}$'
    [[ "$SERVER_IP" =~ $ipv4_re ]] || fatal "Server IP '$SERVER_IP' is not an IPv4 address."
    [[ "$GATEWAY" =~ $ipv4_re ]] || fatal "Gateway '$GATEWAY' is not an IPv4 address."
    [[ "$PREFIX_LENGTH" =~ ^[0-9]+$ ]] && (( PREFIX_LENGTH >= 1 && PREFIX_LENGTH <= 32 )) ||
        fatal "Prefix length '$PREFIX_LENGTH' is not between 1 and 32."
    [[ "$INTERFACE" =~ ^[A-Za-z0-9_.-]+$ ]] || fatal "Interface name '$INTERFACE' is not valid."
    for disk in "$DISK_DEVICE_0" "$DISK_DEVICE_1"; do
        [[ "$disk" =~ ^/dev/[A-Za-z0-9/_-]+$ ]] || fatal "Disk device '$disk' is not valid."
    done
    [[ "$INITRD_MODULES" =~ ^\"[A-Za-z0-9_-]+\"(\ \"[A-Za-z0-9_-]+\")*$ ]] ||
        fatal "Initrd module list '$INITRD_MODULES' is not valid."
    ssh_key_re='^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)|sk-ssh-ed25519@openssh\.com|sk-ecdsa-sha2-nistp256@openssh\.com) [A-Za-z0-9+/]+=*( [^"\\$]*)?$'
    [[ "$SSH_KEY" != *$'\n'* && "$SSH_KEY" =~ $ssh_key_re ]] ||
        fatal "The SSH public key must be a single 'ssh-ed25519 AAAA... comment' line (no quotes, backslashes or \$)."
    [[ "$DOMAIN" =~ ^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$ ]] || fatal "Domain '$DOMAIN' is not valid (lowercase letters, digits, dots and dashes)."

    # stateVersion must stay what the server's state was created with: changing
    # it can switch the PostgreSQL major and leave Postgres unable to start. New
    # servers get 24.11, as they always have; a server with PostgreSQL data keeps
    # the value its current config sets.
    STATE_VERSION="24.11"
    if [[ -n "$(ls -A /var/lib/postgresql 2>/dev/null)" ]]; then
        state_src=/etc/nixos/configuration.nix
        [[ -f /etc/nixos/host.nix ]] && state_src=/etc/nixos/host.nix
        mapfile -t state_versions < <(grep -oP '^\s*system\.stateVersion\s*=\s*"\K[0-9]{2}\.[0-9]{2}(?=";)' "$state_src" 2>/dev/null || true)
        if [[ ${#state_versions[@]} -ne 1 ]]; then
            fatal "PostgreSQL has data, but $state_src doesn't set system.stateVersion exactly once. Write /etc/nixos/host.nix by hand (see server-config/host.nix.example) and re-run."
        fi
        STATE_VERSION="${state_versions[0]}"
        success "Keeping system.stateVersion = \"$STATE_VERSION\" from $state_src (PostgreSQL has data)."
    fi

    cat > "$TMPDIR/host.nix" << NIXEOF
# Host-specific NixOS configuration for this server, imported by
# configuration.nix. Written by server-setup.sh; deploys never touch it. Hand
# edits for this server only (Tailscale, firewall tweaks, extra root keys) go
# here. See server-config/host.nix.example in the repo. Never put secrets here:
# building copies /etc/nixos into the world-readable Nix store; keep them in
# /var/secrets and reference them by path.
{ config, lib, pkgs, modulesPath, ... }:
{
  imports = [
    (modulesPath + "/installer/scan/not-detected.nix")
  ];

  # Hetzner dedicated server: BIOS GRUB on both disks of the RAID 1 that
  # initial-install/disk-config.nix creates.
  boot.loader.grub = {
    enable = true;
    efiSupport = false;
    devices = [ "$DISK_DEVICE_0" "$DISK_DEVICE_1" ];
  };
  boot.initrd.availableKernelModules = [ $INITRD_MODULES ];

  boot.swraid = {
    enable = true;
    mdadmConf = "MAILADDR root";
  };

  fileSystems."/" = {
    device = "/dev/md/root";
    fsType = "ext4";
  };

  fileSystems."/boot" = {
    device = "/dev/md/boot";
    fsType = "ext4";
  };

  networking = {
    useDHCP = false;

    # Must be public: nixbld-firewall.nix rejects builds' traffic to loopback
    # and private addresses.
    nameservers = [ "1.1.1.1" "1.0.0.1" ];

    interfaces."$INTERFACE".ipv4.addresses = [{
      address = "$SERVER_IP";
      prefixLength = $PREFIX_LENGTH;
    }];

    defaultGateway = {
      address = "$GATEWAY";
      interface = "$INTERFACE";
    };

    nat.externalInterface = "$INTERFACE";
  };

  # Every key that may log in as root. Keep them all: dropping one can lock you out.
  users.users.root.openssh.authorizedKeys.keys = [
    "$SSH_KEY"
  ];

  tekton.domain = "$DOMAIN";

  # Never change this on an existing server (see server-config/host.nix.example).
  system.stateVersion = "$STATE_VERSION";
}
NIXEOF
    success "host.nix prepared."
fi

# --- agent-config.nix ---
cp "$SERVER_CONFIG/agent-config.nix" "$TMPDIR/agent-config.nix"
agent_cfg="$TMPDIR/agent-config.nix"

sed -i "s|ssh-ed25519 AAAA\.\.\. your-key-here|$SSH_KEY|g" "$agent_cfg"
sed -i "s|ssh-ed25519 AAAA\.\.\. root-key-here|$ROOT_PUBKEY|g" "$agent_cfg"
success "agent-config.nix prepared."

# Install all configs to /etc/nixos/
info "Installing configuration to /etc/nixos/..."
if [[ "$WRITE_HOST_NIX" == "y" ]]; then
    cp "$TMPDIR/host.nix" /etc/nixos/host.nix
fi
cp "$TMPDIR/agent-config.nix" /etc/nixos/agent-config.nix

# Shared files, copied as is (no placeholders)
cp "$SERVER_CONFIG/configuration.nix" /etc/nixos/configuration.nix
cp "$SERVER_CONFIG/preview.sh" /etc/nixos/preview.sh
cp "$SERVER_CONFIG/agent.sh" /etc/nixos/agent.sh
cp "$SERVER_CONFIG/flake.nix" /etc/nixos/flake.nix
cp "$SERVER_CONFIG/nixbld-firewall.nix" /etc/nixos/nixbld-firewall.nix
success "All NixOS configs installed."

# =============================================================================
# Step 5: Write environment files
# =============================================================================
header "Step 5: Write Environment Files"

info "Creating directories..."
mkdir -p /var/secrets/claude \
    /opt/dashboard/static /opt/preview-webhook \
    /etc/caddy/previews /var/lib/dashboard /var/lib/preview-deploys \
    /var/lib/claude-agents
chmod 755 /var/secrets /var/secrets/claude

info "Writing dashboard.env..."
cat > /var/secrets/dashboard.env << ENVEOF
LISTEN_ADDR=0.0.0.0:3200
DATABASE_URL=postgresql:///dashboard?host=/run/postgresql&user=dashboard
JWT_SECRET=${JWT_SECRET}
SECRETS_ENCRYPTION_KEY=${SECRETS_ENCRYPTION_KEY}
GITHUB_CLIENT_ID=${GITHUB_CLIENT_ID}
GITHUB_CLIENT_SECRET=${GITHUB_CLIENT_SECRET}
GITHUB_REDIRECT_URI=https://dashboard.${DOMAIN}/api/auth/callback
GITHUB_ORG=${GITHUB_ORG}
PREVIEW_DOMAIN=${DOMAIN}
ALLOWED_REPOS=${ALLOWED_REPOS}
PREVIEW_BIN=/run/current-system/sw/bin/preview
AGENT_BIN=/run/current-system/sw/bin/agent
STATIC_DIR=/opt/dashboard/static
GITHUB_WEBHOOK_SECRET=${GITHUB_WEBHOOK_SECRET}
# GitHub App that creates task branches, commits and intake PRs
GITHUB_APP_ID=${GITHUB_APP_ID}
GITHUB_APP_INSTALLATION_ID=${GITHUB_APP_INSTALLATION_ID}
GITHUB_APP_PRIVATE_KEY_PATH=/var/secrets/github-app.pem
ENVEOF
chmod 600 /var/secrets/dashboard.env
success "dashboard.env written."

info "Writing preview.env..."
cat > /var/secrets/preview.env << ENVEOF
GITHUB_WEBHOOK_SECRET=${GITHUB_WEBHOOK_SECRET}
PREVIEW_DOMAIN=${DOMAIN}
WEBHOOK_PORT=3100
ALLOWED_REPOS=${ALLOWED_REPOS}
# GitHub App used by the preview webhook (no GITHUB_TOKEN: PAT auth was removed)
GITHUB_APP_ID=${GITHUB_APP_ID}
GITHUB_APP_INSTALLATION_ID=${GITHUB_APP_INSTALLATION_ID}
GITHUB_APP_PRIVATE_KEY_PATH=/var/secrets/github-app.pem
# SSH public key injected into preview containers (tekton uses this to grant SSH access)
ADMIN_SSH_KEY=${SSH_KEY}
# Sleep previews with no request for this long (e.g. 2h); unset = never.
# Their next request wakes them. See docs/preview-deployments.md.
# PREVIEW_IDLE_TIMEOUT=2h
# Add any repo-specific hostSecrets here, e.g.:
# POSTMARK_API_KEY=...
# GOOGLE_CLIENT_ID=...
# GOOGLE_CLIENT_SECRET=...
ENVEOF
chmod 600 /var/secrets/preview.env
success "preview.env written."

info "Checking GitHub App private key..."
if [[ -f /var/secrets/github-app.pem ]]; then
    if [[ "$(stat -c '%U:%G %a' /var/secrets/github-app.pem)" != "root:root 400" ]]; then
        chown root:root /var/secrets/github-app.pem
        chmod 0400 /var/secrets/github-app.pem
        warn "Fixed /var/secrets/github-app.pem ownership/mode to root:root 0400."
    fi
    success "GitHub App private key present at /var/secrets/github-app.pem (root, 0400)."
else
    warn "/var/secrets/github-app.pem is missing. The preview webhook won't start until it's there."
    warn "Upload it (e.g. re-run setup.sh, or copy it over) and run: chown root:root /var/secrets/github-app.pem && chmod 0400 /var/secrets/github-app.pem"
fi

info "Writing webhook Caddy route..."
cat > /etc/caddy/previews/webhook.caddy << CADDYEOF
webhook.${DOMAIN} {
    import cloudflare_tls
    reverse_proxy localhost:3100
}
CADDYEOF
success "Caddy webhook route written."

# =============================================================================
# Step 6: nixos-rebuild switch
# =============================================================================
header "Step 6: NixOS Rebuild"

info "Running nixos-rebuild switch (this may take a while on first run)..."

gen_before=$(readlink /nix/var/nix/profiles/system)

if ! rebuild_output=$(cd /etc/nixos && nixos-rebuild switch 2>&1); then
    # Check if it failed due to the empty Caddy plugin hash — extract the real hash and retry
    caddy_hash=$(echo "$rebuild_output" | sed -n 's/.*got: *\(sha256-[A-Za-z0-9+/=]*\).*/\1/p' | head -1)
    if [[ -n "$caddy_hash" ]]; then
        warn "Caddy plugin hash was empty. Got: $caddy_hash — patching and retrying..."
        sed -i "s|hash = \".*\";.*# Leave empty on first build.*|hash = \"$caddy_hash\";|" /etc/nixos/configuration.nix
        if ! (cd /etc/nixos && nixos-rebuild switch); then
            warn "nixos-rebuild switch exited with errors on retry, verifying..."
            gen_after=$(readlink /nix/var/nix/profiles/system)
            if [[ "$gen_before" == "$gen_after" ]]; then
                fatal "nixos-rebuild switch failed and no new generation was created."
            fi
            warn "New generation active ($gen_after). Non-critical service errors — safe to continue."
        fi
    else
        warn "nixos-rebuild switch exited with errors, verifying..."
        gen_after=$(readlink /nix/var/nix/profiles/system)
        if [[ "$gen_before" == "$gen_after" ]]; then
            echo "$rebuild_output"
            fatal "nixos-rebuild switch failed and no new generation was created."
        fi
        warn "New generation active ($gen_after). Non-critical service errors — safe to continue."
    fi
fi

success "NixOS rebuild complete."

# Fix Origin CA cert permissions (caddy group only exists after nixos-rebuild)
if [[ -f /var/secrets/cloudflare-origin.pem ]]; then
    info "Setting Origin CA certificate permissions..."
    chown root:caddy /var/secrets/cloudflare-origin.pem /var/secrets/cloudflare-origin-key.pem 2>/dev/null || true
    chmod 640 /var/secrets/cloudflare-origin.pem /var/secrets/cloudflare-origin-key.pem
    success "Certificate permissions set."
fi

# =============================================================================
# Step 7: Build dashboard
# =============================================================================
header "Step 7: Build Dashboard"

info "Building dashboard frontend..."
cd "$SCRIPT_DIR/dashboard/frontend"
nix-shell -p nodejs_22 --run 'npm ci && npm run build'
rm -rf /opt/dashboard/static
cp -r "$SCRIPT_DIR/dashboard/frontend/dist" /opt/dashboard/static
success "Frontend built and deployed."

info "Building dashboard backend (this takes ~2 minutes on first build)..."
cd "$SCRIPT_DIR/dashboard/backend"
nix-shell -p rustc cargo gcc pkg-config --run 'cargo build --release'
systemctl stop dashboard 2>/dev/null || true
cp "$SCRIPT_DIR/dashboard/backend/target/release/dashboard" /opt/dashboard/dashboard
success "Backend built and deployed."

# =============================================================================
# Step 8: Build webhook
# =============================================================================
header "Step 8: Build Webhook"

info "Building preview webhook..."
cp -r "$SERVER_CONFIG/preview-webhook/src" /opt/preview-webhook/src
cp "$SERVER_CONFIG/preview-webhook/package.json" /opt/preview-webhook/
cp "$SERVER_CONFIG/preview-webhook/package-lock.json" /opt/preview-webhook/
cp "$SERVER_CONFIG/preview-webhook/tsconfig.json" /opt/preview-webhook/
cd /opt/preview-webhook
nix-shell -p nodejs_22 --run 'npm ci && npm run build'
success "Preview webhook built."

# =============================================================================
# Step 9: Build container closures
# =============================================================================
header "Step 9: Build Container Closures"

info "Building agent container closure..."
agent build || {
    warn "Agent pre-build failed. The first 'agent create' will build it automatically."
}

info "Skipping preview closures — they are built on demand per-repo."
info "Run 'preview build <owner/repo> <branch>' to pre-warm a closure."

# =============================================================================
# Step 10: Start and verify services
# =============================================================================
header "Step 10: Start Services"

info "Restarting services..."
systemctl restart dashboard preview-webhook
sleep 2

WEBHOOK_STATUS=$(systemctl is-active preview-webhook || true)
DASHBOARD_STATUS=$(systemctl is-active dashboard || true)

if [[ "$WEBHOOK_STATUS" == "active" ]]; then
    success "Preview webhook: running"
else
    error "Preview webhook: $WEBHOOK_STATUS"
    error "Check: journalctl -u preview-webhook -n 20"
fi

if [[ "$DASHBOARD_STATUS" == "active" ]]; then
    success "Dashboard: running"
else
    error "Dashboard: $DASHBOARD_STATUS"
    error "Check: journalctl -u dashboard -n 20"
fi

# =============================================================================
# Step 11: Summary
# =============================================================================
header "Setup Complete!"

echo -e "${GREEN}Your NixOS server is fully configured.${NC}"
echo ""
echo -e "  ${BOLD}Dashboard:${NC}  https://dashboard.${DOMAIN}"
echo -e "  ${BOLD}Webhook:${NC}    https://webhook.${DOMAIN}/webhook/github"
echo ""
echo -e "${BOLD}DNS Records (Cloudflare, all proxied):${NC}"
echo "  A   dashboard   →  $SERVER_IP"
echo "  A   *           →  $SERVER_IP"
echo "  A   @           →  $SERVER_IP"
echo ""
echo -e "${BOLD}GitHub Webhook Setup:${NC}"
echo "  URL:     https://webhook.${DOMAIN}/webhook/github"
echo "  Secret:  $GITHUB_WEBHOOK_SECRET"
echo "  Events:  Pull requests"
echo ""
echo -e "${BOLD}Next Steps:${NC}"
echo ""
echo -e "  1. Log into the dashboard and go to ${CYAN}Settings → AI Provider${NC}"
echo "     to configure your Anthropic or OpenRouter API key."
echo "     Each user must do this before running tasks."
echo ""
echo -e "${BOLD}Ongoing deploys:${NC}"
echo "  From your local machine: ./deploy.sh $SERVER_IP"
echo ""
echo -e "See ${BOLD}README.md${NC} for more details."
