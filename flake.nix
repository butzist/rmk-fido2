{
  description = "RMK fork with FIDO2 over BLE for ESP32-C6 — firmware and development environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = {
    self,
    nixpkgs,
    fenix,
    flake-utils,
    ...
  }:
    flake-utils.lib.eachDefaultSystem (
      system: let
        pkgs = nixpkgs.legacyPackages.${system};
        fenixPkgs = fenix.packages.${system};

        # C6 is riscv32imac; the other targets keep the upstream RMK examples buildable.
        embeddedTargets = [
          "thumbv6m-none-eabi"
          "thumbv7em-none-eabi"
          "thumbv7em-none-eabihf"
          "thumbv8m.main-none-eabihf"
          "riscv32imc-unknown-none-elf"
          "riscv32imac-unknown-none-elf"
        ];

        rustToolchain = fenixPkgs.combine (
          [
            fenixPkgs.stable.cargo
            fenixPkgs.stable.clippy
            fenixPkgs.stable.llvm-tools
            fenixPkgs.stable.rust-analyzer
            fenixPkgs.stable.rust-src
            fenixPkgs.stable.rustc
            fenixPkgs.stable.rustfmt
          ]
          ++ map (target: fenixPkgs.targets.${target}.stable.rust-std) embeddedTargets
        );

        shellPackages = with pkgs; [
          rustToolchain
          cargo-binutils
          cargo-expand
          cargo-nextest
          espflash
          esptool
          espup
          flip-link
          just
          mold
          pkg-config
          llvmPackages.clang
          llvmPackages.libclang
        ];

        firmware = pkgs.rustPlatform.buildRustPackage {
          pname = "rmk-esp32c6-fido2";
          version = "0.1.0";
          src = self;
          sourceRoot = "source/examples/use_rust/esp32c6_ble";
          cargoLock = {
            lockFile = ./examples/use_rust/esp32c6_ble/Cargo.lock;
            # Git dependencies are pinned by revision in the lock file; let Nix
            # fetch them directly instead of tracking per-source output hashes.
            allowBuiltinFetchGit = true;
          };
          nativeBuildInputs = [rustToolchain pkgs.pkg-config];
          # cargoBuildHook always passes the stdenv host target, so build the
          # firmware explicitly instead of relying on CARGO_BUILD_TARGET.
          preBuild = ''
            # trouble-host declares readme = "../README.md", so its doctest
            # include resolves to the vendor root, which Cargo does not copy.
            printf '# trouble-host\n' > "$NIX_BUILD_TOP/cargo-vendor-dir/README.md"
          '';
          buildPhase = ''
            runHook preBuild
            cargo build --release --offline --target riscv32imac-unknown-none-elf -j "$NIX_BUILD_CORES"
            runHook postBuild
          '';
          doCheck = false;
          installPhase = ''
            runHook preInstall
            mkdir -p "$out/firmware"
            cp target/riscv32imac-unknown-none-elf/release/rmk-esp32c6 "$out/firmware/"
            runHook postInstall
          '';
        };
      in {
        formatter = pkgs.alejandra;

        devShells.default = pkgs.mkShell {
          packages = shellPackages;

          env = {
            # Keep host build scripts on the Nix stdenv compiler, and link Rust
            # host binaries with the nixpkgs clang wrapper so the `--ld-path=mold`
            # rustflag resolves against the nixpkgs mold on PATH.
            CC = "${pkgs.stdenv.cc}/bin/cc";
            CXX = "${pkgs.stdenv.cc}/bin/c++";
            CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER = "${pkgs.llvmPackages.clang}/bin/clang";
            CARGO_NET_GIT_FETCH_WITH_CLI = "true";
            LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
            RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
          };
        };

        packages = {
          default = firmware;
          inherit firmware;
        };
      }
    );
}
