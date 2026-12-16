# SwitchBot BLE Monitor

SwitchBot Plug Mini と温湿度計の BLE アドバタイズを常時受信し、一定間隔で InfluxDB に保存するプログラム。
クラウド API・ハブは不要。Linux では BlueZ (D-Bus) を利用する。

## 対応デバイスと記録される値

| measurement | デバイス | fields |
|---|---|---|
| `PlugMini` | Plug Mini (JP / US) | `power` [W], `is_on`, `rssi` |
| `Meter` | 温湿度計 / 温湿度計プラス / 防水温湿度計 / 温湿度計Pro / 温湿度計Pro CO2 | `temperature` [℃], `humidity` [%], `battery` [%], `co2` [ppm, Pro CO2 のみ], `rssi` |

tags: `device`（`SWITCHBOT_DEVICES` で付けた名前。未設定なら MAC）, `mac`

> BLE アドバタイズに含まれるのは消費電力と ON/OFF のみ。クラウド API で取れていた電圧・電流・当日の使用時間（`electricityOfDay`、単位は分）は取得できない。
> 電力量 [Wh] は InfluxDB 側で `power` を積分して求める（例: Flux の `integral(unit: 1h)`）。

## 環境変数

| 名前 | 必須 | 説明 |
|---|---|---|
| `INFLUXDB_URL` | ✓ | write API の URL。`precision` は省略すると `s` が付く（`s` 以外はエラー）。例: `http://localhost:8086/api/v2/write?org=home&bucket=power&precision=s` |
| `INFLUXDB_TOKEN` | ✓ | InfluxDB のトークン |
| `WRITE_INTERVAL_SECS` | | 書き込み間隔（秒、既定 60） |
| `STALL_TIMEOUT_SECS` | | この秒数、対象のデバイスを1件も受信できなければ終了コード 75 で終了する（既定 300、0 で無効） |
| `SWITCHBOT_DEVICES` | | `MAC=名前` のカンマ区切り。設定するとそのデバイスのみ記録。例: `AA:BB:CC:DD:EE:FF=living_plug,11:22:33:44:55:66=bedroom` |

開発時は `.env` に書けば読み込まれる。

## NixOS

flake の NixOS モジュールを使う。

```nix
# flake.nix (システム側)
inputs.switchbot-ble-monitor.url = "github:fuyualice/SwitchBot_BLE_Monitor";

# configuration
imports = [ inputs.switchbot-ble-monitor.nixosModules.default ];
services.switchbot-ble-monitor = {
  enable = true;
  influxdbUrl = "http://localhost:8086/api/v2/write?org=home&bucket=power&precision=s";
  environmentFile = "/run/secrets/switchbot-ble-monitor.env"; # INFLUXDB_TOKEN=...
  devices = {
    "AA:BB:CC:DD:EE:FF" = "living_plug";
    "11:22:33:44:55:66" = "bedroom_meter";
  };
};
```

スキャン中のまま受信だけが止まることがあるので、`stallTimeout`（既定 300 秒）のあいだ1件も受信できなければ、`bluetooth.service` ごと再起動する。対象のデバイスの電源がすべて切れているあいだも、この間隔で再起動を繰り返す。

`hardware.bluetooth.enable = true` はモジュールが設定する。ログは `journalctl -u switchbot-ble-monitor -f`。

### 開発

```sh
nix develop
cargo run
```

デバイスの MAC アドレスは `SWITCHBOT_DEVICES` を空にして起動すると `Found SwitchBot ...` としてログに出る（SwitchBot アプリのデバイス情報でも確認できる）。
