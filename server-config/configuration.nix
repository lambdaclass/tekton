# Tekton services for the host: agent and preview containers, Caddy,
# PostgreSQL, the dashboard and the preview webhook.
#
# This file is shared by every server and has no placeholders: deploy.sh copies
# it to /etc/nixos as is. It holds no hardware. Everything that differs per
# server (boot loader, disks and RAID, network, root SSH keys, domain,
# stateVersion, hand edits such as Tailscale or firewall tweaks) lives in
# /etc/nixos/host.nix, which deploys never touch. See host.nix.example and
# "Host-specific configuration" in docs/deployment-guide.md.
{ config, options, lib, pkgs, ... }:
{
  imports = [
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
    # host.nix must set these. A missing one would leave containers without
    # NAT, root without a login, or a defaulted stateVersion (which can switch
    # the PostgreSQL major and leave Postgres unable to start). NixOS itself
    # refuses a config with no root filesystem or no boot loader target.
    assertions = [
      {
        assertion = options.system.stateVersion.highestPrio < (lib.mkOptionDefault { }).priority;
        message = "host.nix must set system.stateVersion to the server's original value.";
      }
      {
        assertion = config.networking.nat.externalInterface != null;
        message = "host.nix must set networking.nat.externalInterface.";
      }
      {
        assertion = config.users.users.root.openssh.authorizedKeys.keys != [ ];
        message = "host.nix must list root's SSH keys in users.users.root.openssh.authorizedKeys.keys.";
      }
    ];

    # Interfaces, addresses, gateway and nameservers are in host.nix.
    networking = {
      # deploy.sh builds /etc/nixos#nixos-server.
      hostName = "nixos-server";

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
          # Every preview's sleep or wake reloads Caddy; keep the live log
          # WebSockets open across reloads.
          reverse_proxy localhost:3200 {
            stream_close_delay 1h
          }
        }

        import /etc/caddy/previews/*.caddy
      '';
    };

    # Host metrics for the dashboard's Server page. Both bind to localhost only:
    # ve-+ is a trusted interface, so anything on 0.0.0.0 is reachable from agent containers.
    services.prometheus = {
      enable = true;
      listenAddress = "127.0.0.1";
      port = 9090;
      retentionTime = "90d";
      globalConfig.scrape_interval = "15s";
      exporters.node = {
        enable = true;
        listenAddress = "127.0.0.1";
        port = 9100;
      };
      scrapeConfigs = [{
        job_name = "node";
        static_configs = [{ targets = [ "127.0.0.1:9100" ]; }];
      }];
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
        # iptables: preview.sh checks the tekton-nixbld chain before every build.
        # iproute2: `ss` tells preview sleep-idle whether a preview has open connections.
        runtimeInputs = [ iptables iproute2 coreutils gnused nixos-container openssh curl jq postgresql sudo git util-linux ];
        text = builtins.readFile ./preview.sh;
      })
    ];

    # Firewall: allow HTTP (redirects) and HTTPS
    networking.firewall.allowedTCPPorts = [ 80 443 ];

    # Trust container veth interfaces (allows containers to reach host PostgreSQL, etc.)
    # mkBefore keeps them first, so interfaces a host.nix adds (tailscale0) come
    # after them, the order servers had before host.nix.
    networking.firewall.trustedInterfaces = lib.mkBefore [ "ve-+" ];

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

    # Puts previews with no request for the idle timeout set in the dashboard
    # (Admin → Previews; off until set) to sleep. Their next request wakes
    # them through the waker in preview-webhook.
    systemd.services.preview-sleep-idle = {
      description = "Put idle previews to sleep";
      after = [ "caddy.service" ];
      serviceConfig = {
        Type = "oneshot";
        Environment = "PATH=/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin";
        ExecStart = "/run/current-system/sw/bin/preview sleep-idle";
      };
    };
    systemd.timers.preview-sleep-idle = {
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnBootSec = "10min";
        OnUnitActiveSec = "5min";
      };
    };
  };
}
