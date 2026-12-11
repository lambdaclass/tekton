{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Agent CLIs a task can pick instead of Claude Code (dashboard/backend/src/runtime.rs).
    # Pinned to the releases that were reviewed; review a new release before moving a pin.
    # Their flakes keep their own nixpkgs, so moving ours never rebuilds them.
    maki.url = "github:tontinton/maki/v0.7.4";
    omp.url = "github:can1357/oh-my-pi/v19.5.0";
  };

  outputs = { self, nixpkgs, maki, omp, ... }:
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
            omp.packages.${system}.omp
          ];
        }
      ];
    };

  };
}
