{
  description = "rgy — whole-filesystem name search and content search in one stack";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";

  outputs =
    {
      self,
      nixpkgs,
    }:
    let
      version = "0.9.4";
      base = "https://github.com/danalec/rgy/releases/download/rgy-v${version}";

      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      # One release asset per platform. Each digest is the archive's SHA-256 in
      # SRI form (`sha256-` and the base64 of the 32 raw bytes), re-pinned from
      # the release by .github/workflows/release.yml.
      assets = {
        x86_64-linux = {
          file = "rgy-v${version}-x86_64-linux.tar.gz";
          hash = "sha256-SLjH+/KvxCX3UPQY89YGUqsFoSeCuBOp7koro2YP1gs=";
        };
        aarch64-linux = {
          file = "rgy-v${version}-aarch64-linux.tar.gz";
          hash = "sha256-ZaVjoZWh7p0gf5pLaZkq5pB4ZHivm2PFJPtC+rLs/6c=";
        };
        x86_64-darwin = {
          file = "rgy-v${version}-x86_64-apple-darwin.tar.gz";
          hash = "sha256-kIECDsGw8Mh8axJ8YgoDSjdLGcUHTIW07jEBG8QHA3k=";
        };
        aarch64-darwin = {
          file = "rgy-v${version}-aarch64-apple-darwin.tar.gz";
          hash = "sha256-VZWauwAlkR9Aqxiy/ZDThAMIH2biPQyqGfx3LZinBkw=";
        };
      };

      # Instruction-set tuned builds for x86_64 Linux. They are not the
      # default: the portable build selects its kernels at runtime.
      tuned = {
        x86_64-linux = {
          rgy-search-avx2 = {
            file = "rgy-v${version}-avx2-linux.tar.gz";
            hash = "sha256-6XUTStkWlEUhbwu9VZCHx1gTfOcgv6fZ0NLCBy9Lmw0=";
          };
          rgy-search-znver4 = {
            file = "rgy-v${version}-znver4-linux.tar.gz";
            hash = "sha256-kPuzULDDyrnqCMmR3ufEnnTVr7lu65mfSWRtwmi/BIo=";
          };
        };
      };

      # The archive is flat: binaries, documents and the alias are at its
      # root, with no top-level directory. `rgy` is a symlink to searchctl,
      # so installing the link keeps one binary on disk and one name.
      mkRgy =
        pkgs: file: hash:
        pkgs.stdenv.mkDerivation {
          pname = "rgy-search";
          inherit version;

          src = pkgs.fetchurl {
            url = "${base}/${file}";
            inherit hash;
          };

          # The archive holds prebuilt ELF/Mach-O binaries, so on Linux the
          # interpreter and shared-library paths are rewritten for the store,
          # and dlopen'd GUI libraries (FreeType, xkbcommon, GL, X11) are wired
          # onto LD_LIBRARY_PATH so rgxy never falls back to 8x8 bitmap fonts.
          nativeBuildInputs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
            pkgs.autoPatchelfHook
            pkgs.makeWrapper
          ];
          buildInputs = pkgs.lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.stdenv.cc.cc.lib;

          sourceRoot = ".";
          dontBuild = true;
          dontFixup = pkgs.stdenv.hostPlatform.isDarwin;

          installPhase = ''
            runHook preInstall
            mkdir -p "$out/bin" "$out/share/doc/rgy" "$out/share/licenses/rgy"
            for f in searchctl searchd rgy-autostart rgxy; do
              install -m755 "$f" "$out/bin/$f"
            done
            ln -s searchctl "$out/bin/rgy"
            for f in README.md MANUAL.md FORMATS.md PRIVACY.md COPYING NOTICE LICENSE LICENSE-COMMERCIAL; do
              if [ -f "$f" ]; then
                install -m644 "$f" "$out/share/doc/rgy/$f"
              fi
            done
            if [ -d docs ]; then
              cp -r docs "$out/share/doc/rgy/docs"
            fi
            for f in COPYING NOTICE LICENSE LICENSE-COMMERCIAL; do
              if [ -f "$f" ]; then
                install -m644 "$f" "$out/share/licenses/rgy/$f"
              fi
            done
            if [ -f packaging/linux/rgxy.desktop ]; then
              install -Dm644 packaging/linux/rgxy.desktop "$out/share/applications/rgxy.desktop"
              install -Dm644 packaging/linux/rgxy.png "$out/share/icons/hicolor/256x256/apps/rgxy.png"
              install -Dm644 packaging/linux/rgy-tabfilter.xml "$out/share/mime/packages/rgy-tabfilter.xml"
              install -Dm644 packaging/linux/rgy-tabfilter.svg "$out/share/icons/hicolor/scalable/mimetypes/application-x-rgy-tabfilter.svg"
              install -Dm644 packaging/linux/rgy-searchd.service "$out/lib/systemd/user/rgy-searchd.service"
            fi
            if [ -f packaging/linux/rgy-searchd.socket ]; then
              install -Dm644 packaging/linux/rgy-searchd.socket "$out/lib/systemd/user/rgy-searchd.socket"
            fi
            if [ -d packaging/linux/man ]; then
              install -Dm644 packaging/linux/man/rgy.1 "$out/share/man/man1/rgy.1"
              install -Dm644 packaging/linux/man/searchd.1 "$out/share/man/man1/searchd.1"
              install -Dm644 packaging/linux/man/rgxy.1 "$out/share/man/man1/rgxy.1"
              install -Dm644 packaging/linux/man/rgy-autostart.1 "$out/share/man/man1/rgy-autostart.1"
            fi
            if [ -d packaging/linux/completions ]; then
              install -Dm644 packaging/linux/completions/rgy.bash "$out/share/bash-completion/completions/rgy"
              install -Dm644 packaging/linux/completions/_rgy "$out/share/zsh/site-functions/_rgy"
              install -Dm644 packaging/linux/completions/rgy.fish "$out/share/fish/vendor_completions.d/rgy.fish"
            fi
            ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
              wrapProgram "$out/bin/rgxy" \
                --prefix LD_LIBRARY_PATH : "${pkgs.lib.makeLibraryPath [
                  pkgs.freetype
                  pkgs.libxkbcommon
                  pkgs.fontconfig
                  pkgs.libglvnd
                  pkgs.xorg.libX11
                ]}" \
                --prefix PATH : "${pkgs.lib.makeBinPath [
                  pkgs.glib
                  pkgs.wl-clipboard
                  pkgs.xdg-utils
                ]}"
            ''}
            runHook postInstall
          '';

          meta = with pkgs.lib; {
            description = "Whole-filesystem name search and content search in one stack";
            longDescription = ''
              rgy indexes the names on your disks once, then answers which
              file matches and what is inside it in a single query. A name
              query is ranked and typo-tolerant; content queries read through
              rgx's engine. It ships a CLI (searchctl), a daemon that keeps
              the index warm (searchd), a launcher (rgxy), a login-item tool
              (rgy-autostart) and the rgy alias for the CLI.

              This package installs the binaries published on the release;
              the source lives at the homepage.
            '';
            homepage = "https://github.com/danalec/rgy";
            changelog = "https://github.com/danalec/rgy/releases/tag/rgy-v${version}";
            # The binaries are published under the AGPL (the archive's LICENSE
            # is its text). The commercial licence the author also offers is a
            # contract with the author, not a licence a package carries.
            license = licenses.agpl3Only;
            mainProgram = "searchctl";
            sourceProvenance = [ sourceTypes.binaryNativeCode ];
            platforms = platforms.unix;
          };
        };

      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (
        pkgs:
        let
          mk = a: mkRgy pkgs a.file a.hash;
          portable = mk assets.${pkgs.stdenv.hostPlatform.system};
          tunedHere =
            if builtins.hasAttr pkgs.stdenv.hostPlatform.system tuned then
              builtins.mapAttrs (_: a: mkRgy pkgs a.file a.hash) tuned.${pkgs.stdenv.hostPlatform.system}
            else
              { };
        in
        {
          rgy-search = portable;
          default = portable;
        }
        // tunedHere
      );

      apps = forAllSystems (pkgs: {
        default = {
          type = "app";
          program = "${self.packages.${pkgs.stdenv.hostPlatform.system}.default}/bin/searchctl";
          meta.description = "Whole-filesystem name search and content search in one stack";
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [
            cargo
            rustc
            rustfmt
            rust-analyzer
            clippy
            cargo-nextest
            mold
            pkg-config
          ];
        };
      });

      checks = forAllSystems (
        pkgs:
        let
          rgy = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        in
        {
          smoke = pkgs.runCommand "rgy-smoke" { nativeBuildInputs = [ rgy ]; } ''
            export HOME=$TMPDIR
            searchctl --version
            rgy --version
            mkdir -p "$TMPDIR/tree"
            printf 'hello from nix\n' > "$TMPDIR/tree/sample.txt"
            searchctl --root "$TMPDIR/tree" --count sample | grep -qx '1'
            touch "$out"
          '';
        }
      );
    };
}
