//! SwitchBot デバイス（Plug Mini / 温湿度計）の BLE アドバタイズを常時受信し、
//! 一定間隔で最新値を InfluxDB に書き込む。
//!
//! Linux では btleplug が D-Bus 経由で BlueZ を利用する。

mod parser;

use btleplug::api::{Central, CentralEvent, Manager as _, Peripheral as _, ScanFilter};
use btleplug::platform::{Adapter, Manager, PeripheralId};
use dotenvy::dotenv;
use futures::StreamExt;
use parser::{Model, Reading};
use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type BoxError = Box<dyn Error + Send + Sync>;

/// 受信が途絶えたときの終了コード。NixOS モジュールの ExecStopPost がこれを見て bluetooth も再起動する
const EXIT_STALLED: i32 = 75;

struct Config {
    influxdb_url: reqwest::Url,
    influxdb_token: String,
    interval: Duration,
    /// この時間、対象のデバイスを1件も受信できなければ終了する（0 なら終了しない）
    stall_timeout: Duration,
    /// MAC アドレス(大文字) -> 表示名。空なら検出した全 SwitchBot デバイスを記録する。
    devices: HashMap<String, String>,
}

impl Config {
    fn from_env() -> Result<Self, BoxError> {
        let influxdb_url = with_second_precision(
            &env::var("INFLUXDB_URL").map_err(|_| "INFLUXDB_URL must be set.")?,
        )?;
        let influxdb_token =
            env::var("INFLUXDB_TOKEN").map_err(|_| "INFLUXDB_TOKEN must be set.")?;
        let interval = env::var("WRITE_INTERVAL_SECS")
            .ok()
            .map(|s| s.parse::<u64>())
            .transpose()?
            .unwrap_or(60);
        let stall_timeout = env::var("STALL_TIMEOUT_SECS")
            .ok()
            .map(|s| s.parse::<u64>())
            .transpose()?
            .unwrap_or(300);
        // 例: SWITCHBOT_DEVICES="AA:BB:CC:DD:EE:FF=living_plug,11:22:33:44:55:66=bedroom"
        let devices = env::var("SWITCHBOT_DEVICES")
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.trim().is_empty())
            .map(|entry| {
                let (mac, name) = entry.split_once('=').unwrap_or((entry, entry));
                (mac.trim().to_uppercase(), name.trim().to_string())
            })
            .collect();
        Ok(Self {
            influxdb_url,
            influxdb_token,
            interval: Duration::from_secs(interval.max(1)),
            stall_timeout: Duration::from_secs(stall_timeout),
            devices,
        })
    }
}

/// タイムスタンプは秒単位で送るので、write URL の precision を s に揃える。
/// 未指定なら付け足し、s 以外が指定されていればエラーにする
/// （InfluxDB の既定は ns で、そのままだと 1970 年付近に記録されてしまう）。
fn with_second_precision(url: &str) -> Result<reqwest::Url, BoxError> {
    let mut url = reqwest::Url::parse(url).map_err(|e| format!("INFLUXDB_URL is invalid: {e}"))?;
    match url.query_pairs().find(|(k, _)| k == "precision") {
        Some((_, v)) if v == "s" => {}
        Some((_, v)) => {
            return Err(format!("INFLUXDB_URL must use precision=s (got precision={v}).").into());
        }
        None => {
            url.query_pairs_mut().append_pair("precision", "s");
        }
    }
    Ok(url)
}

struct Latest {
    name: String,
    reading: Reading,
    rssi: Option<i16>,
    received_at: SystemTime,
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    dotenv().ok();
    let config = Config::from_env()?;

    let manager = Manager::new().await?;
    let central = manager
        .adapters()
        .await?
        .into_iter()
        .next()
        .ok_or("Bluetooth adapter not found.")?;
    println!("Using adapter: {}", central.adapter_info().await?);

    let mut events = central.events().await?;
    central.start_scan(ScanFilter::default()).await?;

    let client = reqwest::Client::new();
    // アドバタイズ毎に Service Data が載るとは限らないので、判定した種別を覚えておく
    let mut models: HashMap<String, Model> = HashMap::new();
    let mut latest: HashMap<String, Latest> = HashMap::new();
    let mut ticker = tokio::time::interval(config.interval);
    ticker.tick().await;
    let mut last_received = Instant::now();

    loop {
        tokio::select! {
            event = events.next() => {
                let Some(event) = event else {
                    return Err("BLE event stream closed.".into());
                };
                if let Some(id) = peripheral_id(&event) {
                    match handle_advertisement(&central, &id, &config, &mut models, &mut latest).await {
                        Ok(true) => last_received = Instant::now(),
                        Ok(false) => {}
                        Err(e) => eprintln!("failed to read advertisement: {e}"),
                    }
                }
            }
            _ = ticker.tick() => {
                if let Err(e) = flush(&client, &config, &latest).await {
                    eprintln!("failed to write to InfluxDB: {e}");
                }
                // スキャン中のまま、エラーも出さずに受信だけが止まることがある。自分では気づけないので終了して立て直す
                let silent = last_received.elapsed();
                if is_stalled(silent, config.stall_timeout) {
                    eprintln!("No advertisement for {}s. Exiting to restart the scan.", silent.as_secs());
                    std::process::exit(EXIT_STALLED);
                }
            }
        }
    }
}

fn is_stalled(silent: Duration, timeout: Duration) -> bool {
    !timeout.is_zero() && silent >= timeout
}

fn peripheral_id(event: &CentralEvent) -> Option<PeripheralId> {
    match event {
        CentralEvent::DeviceDiscovered(id)
        | CentralEvent::DeviceUpdated(id)
        | CentralEvent::ManufacturerDataAdvertisement { id, .. }
        | CentralEvent::ServiceDataAdvertisement { id, .. }
        | CentralEvent::RssiUpdate { id, .. } => Some(id.clone()),
        _ => None,
    }
}

/// 対象のデバイスの値を読めたら true
async fn handle_advertisement(
    central: &Adapter,
    id: &PeripheralId,
    config: &Config,
    models: &mut HashMap<String, Model>,
    latest: &mut HashMap<String, Latest>,
) -> Result<bool, BoxError> {
    let peripheral = central.peripheral(id).await?;
    let Some(props) = peripheral.properties().await? else {
        return Ok(false);
    };
    let mac = props.address.to_string().to_uppercase();

    let name = if config.devices.is_empty() {
        mac.clone()
    } else {
        match config.devices.get(&mac) {
            Some(name) => name.clone(),
            None => return Ok(false),
        }
    };

    if let Some(model) = parser::model_of(&props.service_data)
        && models.insert(mac.clone(), model).is_none()
    {
        println!("Found SwitchBot {model:?}: {mac} ({name})");
    }
    let Some(&model) = models.get(&mac) else {
        return Ok(false);
    };
    let Some(reading) = parser::parse(model, &props.manufacturer_data, &props.service_data) else {
        return Ok(false);
    };
    latest.insert(
        mac,
        Latest {
            name,
            reading,
            rssi: props.rssi,
            received_at: SystemTime::now(),
        },
    );
    Ok(true)
}

async fn flush(
    client: &reqwest::Client,
    config: &Config,
    latest: &HashMap<String, Latest>,
) -> Result<(), BoxError> {
    let now = SystemTime::now();
    // 2 周期以上アドバタイズが届いていないデバイスは古い値を書き込まない
    let stale = config.interval * 2;
    let body: Vec<String> = latest
        .iter()
        .filter(|(_, l)| now.duration_since(l.received_at).unwrap_or_default() <= stale)
        .map(|(mac, l)| to_line_protocol(mac, l))
        .collect();
    if body.is_empty() {
        println!("No fresh data to write.");
        return Ok(());
    }

    let resp = client
        .post(config.influxdb_url.clone())
        .header("Authorization", format!("Token {}", config.influxdb_token))
        .body(body.join("\n"))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("{status}: {}", resp.text().await.unwrap_or_default()).into());
    }
    println!("Wrote {} point(s).", body.len());
    Ok(())
}

fn to_line_protocol(mac: &str, l: &Latest) -> String {
    let (measurement, mut fields) = match &l.reading {
        Reading::PlugMini { is_on, power } => (
            "PlugMini",
            vec![format!("power={power}"), format!("is_on={is_on}")],
        ),
        Reading::Meter {
            temperature,
            humidity,
            battery,
            co2,
        } => {
            let mut f = vec![
                format!("temperature={temperature}"),
                format!("humidity={humidity}i"),
            ];
            if let Some(b) = battery {
                f.push(format!("battery={b}i"));
            }
            if let Some(c) = co2 {
                f.push(format!("co2={c}i"));
            }
            ("Meter", f)
        }
    };
    if let Some(rssi) = l.rssi {
        fields.push(format!("rssi={rssi}i"));
    }
    let ts = l
        .received_at
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!(
        "{measurement},device={},mac={} {} {ts}",
        escape_tag(&l.name),
        escape_tag(mac),
        fields.join(",")
    )
}

fn escape_tag(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(',', "\\,")
        .replace('=', "\\=")
        .replace(' ', "\\ ")
}

#[cfg(test)]
mod tests {
    use super::{is_stalled, with_second_precision};
    use std::time::Duration;

    #[test]
    fn stalls_only_after_timeout() {
        let s = Duration::from_secs;
        assert!(!is_stalled(s(299), s(300)));
        assert!(is_stalled(s(300), s(300)));
        assert!(!is_stalled(s(100_000), s(0)), "0 なら見張らない");
    }

    #[test]
    fn precision_is_appended_when_missing() {
        let url = with_second_precision("http://localhost:8086/api/v2/write?org=home&bucket=power")
            .unwrap();
        assert_eq!(
            url.as_str(),
            "http://localhost:8086/api/v2/write?org=home&bucket=power&precision=s"
        );
    }

    #[test]
    fn precision_s_is_kept() {
        let src = "http://localhost:8086/api/v2/write?org=home&bucket=power&precision=s";
        assert_eq!(with_second_precision(src).unwrap().as_str(), src);
    }

    #[test]
    fn other_precision_is_rejected() {
        assert!(with_second_precision("http://localhost:8086/api/v2/write?precision=ns").is_err());
    }
}
