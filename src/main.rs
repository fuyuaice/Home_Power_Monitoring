use base64::{Engine as _, engine::general_purpose};
use dotenvy::dotenv;
use hmac::{Hmac, Mac};
use reqwest;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::Deserialize;
use sha2::Sha256;
use std::env;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Deserialize, Debug)]
struct Response {
    body: SwitchBotPlugMini,
}

#[derive(Deserialize, Debug)]
struct SwitchBotPlugMini {
    voltage: f64,
    weight: f64,
    electricityOfDay: i64,
    electricCurrent: f64,
}

async fn generate_switchbot_headers(
    token: &str,
    secret: &str,
) -> Result<HeaderMap, Box<dyn std::error::Error>> {
    let nonce = Uuid::new_v4();
    let t = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();

    let string_to_sign = format!("{}{}{}", token, t, nonce);

    // HMAC-SHA256 署名
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC can take key of any size");
    mac.update(string_to_sign.as_bytes());
    let result = mac.finalize().into_bytes();

    //// Base64 エンコード
    let sign = general_purpose::STANDARD.encode(result);

    // リクエスト送信例 (SwitchBot デバイスリスト取得)
    let mut headers = HeaderMap::new();
    headers.insert("Authorization", HeaderValue::from_str(token).unwrap());
    headers.insert("sign", HeaderValue::from_str(&sign).unwrap());
    headers.insert("t", HeaderValue::from_str(&t.to_string()).unwrap());
    headers.insert("nonce", HeaderValue::from_str(&nonce.to_string()).unwrap());

    Ok(headers)
}

async fn get_device_list(token: &str, secret: &str) -> Result<(), Box<dyn std::error::Error>> {
    let headers = generate_switchbot_headers(&token, &secret).await?;
    let client = reqwest::Client::builder()
        .default_headers(headers)
        .build()?;
    let resp = client
        .get("https://api.switch-bot.com/v1.1/devices")
        .send()
        .await?;

    let body = resp.text().await?;
    println!("{}", body);

    Ok(())
}

async fn get_data(
    switchbot_url: &str,
    switchbot_token: &str,
    switchbot_secret: &str,
) -> SwitchBotPlugMini {
    let headers = generate_switchbot_headers(&switchbot_token, &switchbot_secret)
        .await
        .unwrap();
    let client = reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap();
    let response = client.get(switchbot_url).send().await.unwrap();

    let body = response.text().await.unwrap();
    //println!("{}", body);
    let parsed: Response = serde_json::from_str(&body).unwrap();
    println!("{:?}", parsed);

    parsed.body
}

async fn upload_data_influxdb(
    url: &str,
    token: &str,
    data: SwitchBotPlugMini,
) -> Result<(), Box<dyn std::error::Error>> {
    let client = reqwest::Client::new();

    let plugmini_data = format!(
        "PlugMini voltage={},weight={},electricityOfDay={},electricCurrent={} {}",
        data.voltage,
        data.weight,
        data.electricityOfDay,
        data.electricCurrent,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    );

    let mut headers = HeaderMap::new();
    headers.insert(
        "Authorization",
        HeaderValue::from_str(&format!("Token {}", token)).unwrap(),
    );

    let request = client
        .post(url)
        .headers(headers)
        .body(plugmini_data)
        .send()
        .await?;

    let body = request.text().await?;
    println!("{}", body);

    Ok(())
}

#[tokio::main]
async fn main() {
    dotenv().ok();
    let switchbot_url = env::var("SWITCHBOT_URL").expect("SWITCHBOT_URL must be set.");
    let switchbot_token = env::var("SWITCHBOT_TOKEN").expect("SWITCHBOT_TOKEN must be set.");
    let switchbot_secret = env::var("SWITCHBOT_SECRET").expect("SWITCHBOT_SECRET must be set.");
    let influxdb_url = env::var("INFLUXDB_URL").expect("INFLUXDB_URL must be set.");
    let influxdb_token = env::var("INFLUXDB_TOKEN").expect("INFLUXDB_TOKEN must be set.");

    //get_device_list(&switchbot_token, &switchbot_secret).await;
    let switchbot_data = get_data(&switchbot_url, &switchbot_token, &switchbot_secret).await;
    upload_data_influxdb(&influxdb_url, &influxdb_token, switchbot_data)
        .await
        .unwrap()
}
