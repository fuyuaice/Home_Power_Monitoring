//! SwitchBot の BLE アドバタイズパケットの解析。
//!
//! フォーマットは SwitchBot 公式の BLE API ドキュメントおよび pySwitchBot の実装に準拠。
//! - Manufacturer Data: Company ID 0x0969, 先頭 6 バイトがデバイスの MAC アドレス
//! - Service Data: UUID 0xFD3D (旧ファームは 0x0D00), 先頭バイトの下位 7bit がデバイス種別

use std::collections::HashMap;
use uuid::Uuid;

pub const SWITCHBOT_COMPANY_ID: u16 = 0x0969;
pub const SERVICE_UUID: Uuid = Uuid::from_u128(0x0000fd3d_0000_1000_8000_00805f9b34fb);
pub const SERVICE_UUID_LEGACY: Uuid = Uuid::from_u128(0x00000d00_0000_1000_8000_00805f9b34fb);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    PlugMini,
    /// Meter / Meter Plus / Outdoor Meter / Meter Pro / Meter Pro CO2
    Meter,
}

impl Model {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b & 0x7f {
            b'g' | b'j' => Some(Model::PlugMini), // US / JP
            b'T' | b'i' | b'w' | b'4' | b'5' => Some(Model::Meter),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reading {
    PlugMini {
        is_on: bool,
        /// 消費電力 [W]（クラウド API の `weight` に相当）
        power: f64,
    },
    Meter {
        /// 温度 [℃]
        temperature: f64,
        /// 湿度 [%]
        humidity: u8,
        /// 電池残量 [%]
        battery: Option<u8>,
        /// CO2 濃度 [ppm]（Meter Pro CO2 のみ）
        co2: Option<u16>,
    },
}

/// Service Data からデバイス種別を判定する。
pub fn model_of(service_data: &HashMap<Uuid, Vec<u8>>) -> Option<Model> {
    switchbot_service_data(service_data)
        .and_then(|d| d.first())
        .and_then(|&b| Model::from_byte(b))
}

fn switchbot_service_data(service_data: &HashMap<Uuid, Vec<u8>>) -> Option<&Vec<u8>> {
    service_data
        .get(&SERVICE_UUID)
        .or_else(|| service_data.get(&SERVICE_UUID_LEGACY))
}

pub fn parse(
    model: Model,
    manufacturer_data: &HashMap<u16, Vec<u8>>,
    service_data: &HashMap<Uuid, Vec<u8>>,
) -> Option<Reading> {
    let mfr = manufacturer_data
        .get(&SWITCHBOT_COMPANY_ID)
        .map(Vec::as_slice);
    let svc = switchbot_service_data(service_data).map(Vec::as_slice);
    match model {
        Model::PlugMini => parse_plug_mini(mfr?),
        Model::Meter => parse_meter(mfr, svc),
    }
}

fn parse_plug_mini(mfr: &[u8]) -> Option<Reading> {
    if mfr.len() < 12 {
        return None;
    }
    let raw = u16::from_be_bytes([mfr[10], mfr[11]]) & 0x7fff;
    Some(Reading::PlugMini {
        is_on: mfr[7] == 0x80,
        power: raw as f64 / 10.0,
    })
}

fn parse_meter(mfr: Option<&[u8]>, svc: Option<&[u8]>) -> Option<Reading> {
    // 新しいファームは Manufacturer Data に、古いものは Service Data に温湿度が入る
    let temp = match (mfr, svc) {
        (Some(m), _) if m.len() >= 11 => &m[8..11],
        (_, Some(s)) if s.len() >= 6 => &s[3..6],
        _ => return None,
    };
    let sign = if temp[1] & 0x80 != 0 { 1.0 } else { -1.0 };
    let temperature = sign * ((temp[1] & 0x7f) as f64 + (temp[0] & 0x0f) as f64 / 10.0);
    let humidity = temp[2] & 0x7f;
    let battery = svc.filter(|s| s.len() >= 3).map(|s| s[2] & 0x7f);
    let co2 = match (svc.and_then(|s| s.first()), mfr) {
        (Some(&b), Some(m)) if b & 0x7f == b'5' && m.len() >= 15 => {
            Some(u16::from_be_bytes([m[13], m[14]]))
        }
        _ => None,
    };
    Some(Reading::Meter {
        temperature,
        humidity,
        battery,
        co2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn maps(mfr: &[u8], svc: &[u8]) -> (HashMap<u16, Vec<u8>>, HashMap<Uuid, Vec<u8>>) {
        (
            HashMap::from([(SWITCHBOT_COMPANY_ID, mfr.to_vec())]),
            HashMap::from([(SERVICE_UUID, svc.to_vec())]),
        )
    }

    #[test]
    fn plug_mini() {
        // 0x80 = ON, 0x04D2 = 1234 -> 123.4W
        let (m, s) = maps(
            &[
                0x60, 0x55, 0xf9, 0x00, 0x00, 0x01, 0x10, 0x80, 0x00, 0x30, 0x04, 0xd2,
            ],
            &[b'j'],
        );
        assert_eq!(model_of(&s), Some(Model::PlugMini));
        assert_eq!(
            parse(Model::PlugMini, &m, &s),
            Some(Reading::PlugMini {
                is_on: true,
                power: 123.4
            })
        );
    }

    #[test]
    fn meter_from_manufacturer_data() {
        // 25.3℃, 48%, battery 90%
        let (m, s) = maps(
            &[
                0xc0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x00, 0x00, 0x03, 0x99, 0x30,
            ],
            &[b'w', 0x00, 90],
        );
        assert_eq!(model_of(&s), Some(Model::Meter));
        assert_eq!(
            parse(Model::Meter, &m, &s),
            Some(Reading::Meter {
                temperature: 25.3,
                humidity: 48,
                battery: Some(90),
                co2: None
            })
        );
    }

    #[test]
    fn meter_negative_temperature_from_service_data() {
        // -5.2℃, 70%
        let m = HashMap::new();
        let s = HashMap::from([(SERVICE_UUID, vec![b'T', 0x00, 0xe4, 0x02, 0x05, 0x46])]);
        assert_eq!(
            parse(Model::Meter, &m, &s),
            Some(Reading::Meter {
                temperature: -5.2,
                humidity: 70,
                battery: Some(100),
                co2: None
            })
        );
    }
}
