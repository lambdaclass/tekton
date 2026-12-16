{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Agent CLIs a task can pick instead of Claude Code (dashboard/backend/src/runtime.rs).
    # Pinned to the releases that were reviewed; review a new release before moving a pin.
    # maki v0.7.4, from its own flake.
    maki.url = "github:tontinton/maki/v0.7.4";
    # omp v19.5.0, from the nixpkgs commit that packaged it (its own flake adds a binary
    # cache and more inputs). Used for omp alone, so moving our nixpkgs never rebuilds it.
    nixpkgs-omp.url = "github:NixOS/nixpkgs/8852a48431330e8acb970fe973134778c52baec3";
  };

  outputs = { self, nixpkgs, maki, nixpkgs-omp, ... }:
  let
    system = "x86_64-linux";
    pkgs = import nixpkgs {
      inherit system;
      config.allowUnfree = true;
    };
  in {
    # Host server configuration
    nixosConfigurations.nixos-server = nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        { nixpkgs.pkgs = pkgs; }
        ./configuration.nix
      ];
    };

    # Agent container configuration (built by `agent build`, used by `agent create`)
    nixosConfigurations.agent = nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        { nixpkgs.pkgs = pkgs; }
        ./agent-config.nix
        # Here rather than in agent-config.nix, which is per server and never deployed.
        {
          environment.systemPackages = [
            maki.packages.${system}.default
            nixpkgs-omp.legacyPackages.${system}.omp
          ];
          # Lets agents run `nix build`, `nix develop` and other flake commands in a repo.
          # Client side only: builds go to the host's nix-daemon, which has its own settings.
          nix.settings.experimental-features = [ "nix-command" "flakes" ];
        }
      ];
    };

  };
}
