# Main NixOS configuration for Hetzner server with nspawn agent containers.
#
# This file is shared by every server and has no placeholders: deploy.sh copies
# it to /etc/nixos as is. Everything that differs per server (disks, network,
# root SSH keys, domain, stateVersion, hand edits such as Tailscale or firewall
# tweaks) lives in /etc/nixos/host.nix, which deploys never touch. See
# host.nix.example and "Host-specific configuration" in docs/deployment-guide.md.
{ config, options, lib, pkgs, modulesPath, ... }:
{
  imports = [
    (modulesPath + "/installer/scan/not-detected.nix")
    # Keeps Nix builds of untrusted preview configs off local services.
    ./nixbld-firewall.nix
    ./host.nix
  ];

  options.tekton.domain = lib.mkOption {
    type = lib.types.strMatching "[a-z0-9]([a-z0-9.-]*[a-z0-9])?";
    example = "example.com";
    description = "Preview domain; the dashboard is served at dashboard.<domain>.";
  };

  config = {
    # host.nix must set these. A missing one would boot a server with no network,
    # no root login, or a defaulted stateVersion (which can switch the
    # PostgreSQL major and leave Postgres unable to start).
    assertions = [
      {
        assertion = options.system.stateVersion.highestPrio < (lib.mkOptionDefault { }).priority;
        message = "host.nix must set system.stateVersion to the server's original value.";
      }
      {
        assertion = config.boot.loader.grub.devices != [ ];
        message = "host.nix must set boot.loader.grub.devices.";
      }
      {
        assertion = config.networking.nat.externalInterface != null;
        message = "host.nix must set networking.nat.externalInterface.";
      }
      {
        assertion = config.networking.defaultGateway != null;
        message = "host.nix must set networking.defaultGateway.";
      }
      {
        assertion = config.users.users.root.openssh.authorizedKeys.keys != [ ];
        message = "host.nix must list root's SSH keys in users.users.root.openssh.authorizedKeys.keys.";
      }
    ];

    # Boot configuration (the GRUB devices are in host.nix)
    boot.loader.grub = {
      enable = true;
      efiSupport = false;
    };

    boot.swraid = {
      enable = true;
      mdadmConf = "MAILADDR root";
    };

    # Filesystems (created by disko during initial install)
    fileSystems."/" = {
      device = "/dev/md/root";
      fsType = "ext4";
    };

    fileSystems."/boot" = {
      device = "/dev/md/boot";
      fsType = "ext4";
    };

    # Network configuration (addresses and gateway are in host.nix)
    networking = {
      hostName = "nixos-server";
      useDHCP = false;

      # Shared, not per host: nixbld-firewall.nix rejects builds' traffic to
      # loopback and private addresses, so the resolvers must be public.
      nameservers = [ "1.1.1.1" "1.0.0.1" ];

      # Enable NAT for agent containers (ve-+ matches all container veth interfaces).
      # host.nix sets externalInterface.
      nat = {
        enable = true;
        internalInterfaces = [ "ve-+" ];
      };
    };

    # SSH
    services.openssh = {
      enable = true;
      settings = {
        PermitRootLogin = "prohibit-password";
        PasswordAuthentication = false;
      };
    };

    # Enable IP forwarding for container NAT
    boot.kernel.sysctl."net.ipv4.ip_forward" = 1;

    # Required for imperative nixos-container create/start/stop
    boot.enableContainers = true;

    # Enable flakes (needed by `agent build` to evaluate the agent flake output)
    nix.settings.experimental-features = [ "nix-command" "flakes" ];

    # PostgreSQL for preview deployments and dashboard
    services.postgresql = {
      enable = true;
      enableTCPIP = true;
      settings = {
        listen_addresses = "*";
      };
      authentication = ''
        local dashboard dashboard peer map=dashboard
        local all all peer
        host all all 10.100.0.0/16 md5
      '';
      identMap = ''
        dashboard root dashboard
      '';
      ensureDatabases = [ "dashboard" ];
      ensureUsers = [{
        name = "dashboard";
        ensureDBOwnership = true;
      }];
    };

    # Caddy reverse proxy for preview deployments (TLS via Cloudflare Origin CA)
    services.caddy = {
      enable = true;
      extraConfig = ''
        (cloudflare_tls) {
          tls /var/secrets/cloudflare-origin.pem /var/secrets/cloudflare-origin-key.pem
        }

        dashboard.${config.tekton.domain} {
          import cloudflare_tls
          reverse_proxy localhost:3200
        }

        import /etc/caddy/previews/*.caddy
      '';
    };

    environment.systemPackages = with pkgs; [
      vim
      git
      curl
      htop
      tmux
      claude-code  # For initial credential setup on host
      nodejs_22   # For building/running the preview webhook
      postgresql  # For preview DB management (psql)
      chromium   # For headless screenshot capture
      (pkgs.writeShellApplication {
        name = "agent";
        runtimeInputs = [ nixos-container openssh ];
        text = builtins.readFile ./agent.sh;
      })
      (pkgs.writeShellApplication {
        name = "preview";
        runtimeInputs = [ coreutils gnused nixos-container openssh curl jq postgresql sudo git util-linux ];
        text = builtins.readFile ./preview.sh;
      })
    ];

    # Firewall: allow HTTP (redirects) and HTTPS
    networking.firewall.allowedTCPPorts = [ 80 443 ];

    # Trust container veth interfaces (allows containers to reach host PostgreSQL, etc.)
    networking.firewall.trustedInterfaces = [ "ve-+" ];

    # Dashboard service
    systemd.services.dashboard = {
      description = "Preview Dashboard";
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" "caddy.service" "postgresql.service" ];
      requires = [ "postgresql.service" ];
      serviceConfig = {
        Type = "simple";
        Environment = "PATH=/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin";
        ExecStartPre = "${pkgs.coreutils}/bin/mkdir -p /var/lib/dashboard";
        ExecStart = "/opt/dashboard/dashboard";
        Restart = "always";
        RestartSec = 5;
        EnvironmentFile = "/var/secrets/dashboard.env";
        WorkingDirectory = "/opt/dashboard";
      };
    };

    # GitHub PR Preview Webhook service
    systemd.services.preview-webhook = {
      description = "GitHub PR Preview Webhook";
      wantedBy = [ "multi-user.target" ];
      after = [ "network.target" "caddy.service" "postgresql.service" ];
      serviceConfig = {
        Type = "simple";
        Environment = "PATH=/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin";
        ExecStart = "${pkgs.nodejs_22}/bin/node /opt/preview-webhook/dist/index.js";
        Restart = "always";
        RestartSec = 5;
        EnvironmentFile = "/var/secrets/preview.env";
        WorkingDirectory = "/opt/preview-webhook";
      };
    };
  };
}
