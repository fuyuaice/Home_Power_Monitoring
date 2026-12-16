{
  description = "SwitchBot Plug Mini / 温湿度計のデータを BLE で取得して InfluxDB に保存する";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAllSystems (pkgs: {
        default = pkgs.rustPlatform.buildRustPackage {
          pname = "switchbot-ble-monitor";
          version = "0.1.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.dbus ];
          meta.mainProgram = "switchbot-ble-monitor";
        };
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.default ];
          packages = [ pkgs.cargo pkgs.rustc pkgs.rust-analyzer pkgs.clippy pkgs.rustfmt pkgs.bluez ];
        };
      });

      nixosModules.default = { config, lib, pkgs, ... }:
        let
          cfg = config.services.switchbot-ble-monitor;
          # 受信が途絶えて終了したとき（終了コード 75）だけ、bluetooth も再起動する。待たずに頼むだけなので、
          # このサービスは RestartSec のあと、bluetooth が上がってから起動し直す
          recover = pkgs.writeShellScript "switchbot-ble-recover" ''
            if [ "''${EXIT_STATUS:-}" = 75 ]; then
              echo "restarting bluetooth.service"
              ${config.systemd.package}/bin/systemctl --no-block restart bluetooth.service
            fi
          '';
        in
        {
          options.services.switchbot-ble-monitor = {
            enable = lib.mkEnableOption "SwitchBot BLE monitor";

            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
            };

            influxdbUrl = lib.mkOption {
              type = lib.types.str;
              example = "http://localhost:8086/api/v2/write?org=home&bucket=power&precision=s";
              description = "InfluxDB の write API の URL（precision は省略すると s が付く。s 以外はエラー）。";
            };

            interval = lib.mkOption {
              type = lib.types.ints.positive;
              default = 60;
              description = "InfluxDB に書き込む間隔（秒）。";
            };

            stallTimeout = lib.mkOption {
              type = lib.types.ints.unsigned;
              default = 300;
              description = "この秒数、対象のデバイスを1件も受信できなければ、bluetooth ごと再起動する（0 なら見張らない）。";
            };

            devices = lib.mkOption {
              type = lib.types.attrsOf lib.types.str;
              default = { };
              example = { "AA:BB:CC:DD:EE:FF" = "living_plug"; "11:22:33:44:55:66" = "bedroom_meter"; };
              description = "MAC アドレス -> 表示名。空の場合は検出した全 SwitchBot デバイスを記録する。";
            };

            environmentFile = lib.mkOption {
              type = lib.types.path;
              example = "/run/secrets/switchbot-ble-monitor.env";
              description = "INFLUXDB_TOKEN=... を書いたファイル（Nix store に置かないこと）。";
            };
          };

          config = lib.mkIf cfg.enable {
            hardware.bluetooth.enable = true;

            systemd.services.switchbot-ble-monitor = {
              description = "SwitchBot BLE monitor";
              wantedBy = [ "multi-user.target" ];
              after = [ "bluetooth.service" "network-online.target" ];
              wants = [ "network-online.target" ];
              requires = [ "bluetooth.service" ];
              environment = {
                INFLUXDB_URL = cfg.influxdbUrl;
                WRITE_INTERVAL_SECS = toString cfg.interval;
                STALL_TIMEOUT_SECS = toString cfg.stallTimeout;
                SWITCHBOT_DEVICES =
                  lib.concatStringsSep "," (lib.mapAttrsToList (mac: name: "${mac}=${name}") cfg.devices);
              };
              serviceConfig = {
                ExecStart = lib.getExe cfg.package;
                ExecStopPost = "+${recover}";   # bluetooth の再起動に root が要る
                EnvironmentFile = cfg.environmentFile;
                Restart = "always";
                RestartSec = 10;
                DynamicUser = true;
                NoNewPrivileges = true;
                ProtectSystem = "strict";
                ProtectHome = true;
                PrivateTmp = true;
              };
            };
          };
        };
    };
}
