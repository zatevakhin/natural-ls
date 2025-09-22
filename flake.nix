{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = {
    self,
    nixpkgs,
    rust-overlay,
    flake-utils,
  }:
    flake-utils.lib.eachDefaultSystem (system: let
      overlays = [(import rust-overlay)];
      pkgs = import nixpkgs {
        inherit system overlays;
      };

      rustToolchain = (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml).override {
        extensions = ["rust-src"];
      };

      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);

      natural_syntax = pkgs.rustPlatform.buildRustPackage {
        pname = cargoToml.package.name;
        version = cargoToml.package.version;
        src = self;
        nativeBuildinputs = with pkgs; [pkg-config];
        #buildInputs = with pkgs; [libtorch-bin];

        cargoLock = {
          lockFile = ./Cargo.lock;
        };
      };
    in {
      packages.default = natural_syntax;

      apps.default = flake-utils.lib.mkApp {
        drv = natural_syntax;
      };

      devShells.default = pkgs.mkShell {
        buildInputs = with pkgs; [
          rustToolchain
          pkg-config
          openssl
        ];

        packages = with pkgs; [unzip];

        shellHook = ''
          export PS1="(env:shell) $PS1"
        '';
      };
    });
}
