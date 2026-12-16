use crate::config::FeishuConfig;
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{FixedOffset, TimeZone, Utc};
use parking_lot::{Mutex, RwLock};
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn format_cst_time(ms: i64) -> String {
    let cst = FixedOffset::east_opt(8 * 3600).unwrap();
    let secs = ms.div_euclid(1000);
    cst.timestamp_opt(secs, 0)
        .single()
        .unwrap_or_else(|| Utc::now().with_timezone(&cst))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub fn format_cst_date(ms: i64) -> String {
    let cst = FixedOffset::east_opt(8 * 3600).unwrap();
    let secs = ms.div_euclid(1000);
    cst.timestamp_opt(secs, 0)
        .single()
        .unwrap_or_else(|| Utc::now().with_timezone(&cst))
        .format("%Y-%m-%d")
        .to_string()
}

pub fn cst_midnight_ms(ms: i64) -> i64 {
    let cst = FixedOffset::east_opt(8 * 3600).unwrap();
    let date_str = format_cst_date(ms);
    chrono::NaiveDate::parse_from_str(&date_str, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|dt| cst.from_local_datetime(&dt).single())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(ms - 3600_000)
}

pub fn decrypt_feishu_payload(encrypt_b64: &str, encrypt_key: &str) -> Result<Value> {
    let key_hash = Sha256::digest(encrypt_key.as_bytes());
    let raw = STANDARD
        .decode(encrypt_b64.trim())
        .map_err(|e| anyhow!("Invalid Feishu base64 payload: {}", e))?;
    if raw.len() <= 16 {
        return Err(anyhow!("Encrypted Feishu payload too short"));
    }
    let iv = &raw[..16];
    let mut buf = raw[16..].to_vec();
    let decrypted = Aes256CbcDec::new(key_hash.as_slice().into(), iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| anyhow!("Feishu AES-256-CBC decryption failed"))?;
    let val: Value = serde_json::from_slice(decrypted)?;
    Ok(val)
}

#[derive(Default)]
struct CachedTenantToken {
    token: String,
    expires_at_ms: i64,
    last_sent_at: String,
    last_error: String,
}

pub struct FeishuNotifier {
    cfg: RwLock<FeishuConfig>,
    brand_title: String,
    http: Client,
    cache: Mutex<CachedTenantToken>,
    pub total_sent: AtomicU64,
    pub total_errors: AtomicU64,
}

impl FeishuNotifier {
    pub fn new(cfg: FeishuConfig, brand_title: String, http: Client) -> Self {
        Self {
            cfg: RwLock::new(cfg),
            brand_title,
            http,
            cache: Mutex::new(CachedTenantToken::default()),
            total_sent: AtomicU64::new(0),
            total_errors: AtomicU64::new(0),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.cfg.read().is_configured()
    }

    pub fn encrypt_key(&self) -> String {
        self.cfg.read().encrypt_key.clone()
    }

    pub fn webhook_url(&self) -> String {
        self.cfg.read().webhook_url.clone()
    }

    pub fn set_webhook_url(&self, url: String) {
        self.cfg.write().webhook_url = url.trim().to_string();
    }

    pub fn status_json(&self) -> Value {
        let last_sent = self.cache.lock().last_sent_at.clone();
        json!({
            "configured": self.is_configured(),
            "totalSent": self.total_sent.load(Ordering::Relaxed),
            "totalErrors": self.total_errors.load(Ordering::Relaxed),
            "lastSentAt": last_sent,
        })
    }

    async fn get_tenant_token(&self) -> Result<String> {
        let now = now_unix_ms();
        {
            let guard = self.cache.lock();
            if !guard.token.is_empty() && now < guard.expires_at_ms {
                return Ok(guard.token.clone());
            }
        }

        let (app_id, app_secret) = {
            let c = self.cfg.read();
            (c.app_id.clone(), c.app_secret.clone())
        };
        let resp = self
            .http
            .post("https://open.feishu.cn/open-apis/auth/v3/tenant_access_token/internal")
            .timeout(Duration::from_secs(12))
            .json(&json!({
                "app_id": app_id,
                "app_secret": app_secret,
            }))
            .send()
            .await?;
        let data: Value = resp.json().await?;
        if data.get("code").and_then(|v| v.as_i64()) != Some(0) {
            return Err(anyhow!("Feishu token error: {}", data));
        }
        let tok = data
            .get("tenant_access_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if tok.is_empty() {
            return Err(anyhow!("Empty Feishu tenant_access_token"));
        }
        let expire_sec = data.get("expire").and_then(|v| v.as_i64()).unwrap_or(7200).saturating_sub(300).max(300);
        let mut guard = self.cache.lock();
        guard.token = tok.clone();
        guard.expires_at_ms = now + expire_sec * 1000;
        Ok(tok)
    }

    pub fn build_digest_card(
        &self,
        template: &str,
        title: &str,
        tag_text: &str,
        tag_color: &str,
        kpis: &[(&str, String)],
        sections: &[(&str, Vec<String>)],
        footer_note: &str,
        dashboard_url: &str,
    ) -> Value {
        let mut elements = Vec::new();
        if !kpis.is_empty() {
            let cols: Vec<Value> = kpis
                .iter()
                .map(|(label, val)| {
                    json!({
                        "tag": "column",
                        "width": "weighted",
                        "weight": 1,
                        "vertical_align": "top",
                        "elements": [{
                            "tag": "markdown",
                            "content": format!("{}\n**{}**", label, val),
                        }]
                    })
                })
                .collect();
            elements.push(json!({
                "tag": "column_set",
                "flex_mode": "bisect",
                "background_style": "grey",
                "horizontal_spacing": "medium",
                "columns": cols,
            }));
        }

        for (heading, lines) in sections {
            if lines.is_empty() {
                continue;
            }
            if !elements.is_empty() {
                elements.push(json!({ "tag": "hr" }));
            }
            let body = lines.join("\n");
            let content = if heading.is_empty() {
                body
            } else {
                format!("**{}**\n{}", heading, body)
            };
            elements.push(json!({
                "tag": "markdown",
                "content": content,
            }));
        }

        if !footer_note.is_empty() {
            elements.push(json!({ "tag": "hr" }));
            elements.push(json!({
                "tag": "markdown",
                "content": format!("<font color='grey'>{}</font>", footer_note),
            }));
        }

        if !dashboard_url.is_empty() {
            if footer_note.is_empty() && !elements.is_empty() {
                elements.push(json!({ "tag": "hr" }));
            }
            elements.push(json!({
                "tag": "button",
                "text": { "tag": "plain_text", "content": format!("打开{}", self.brand_title) },
                "type": "default",
                "width": "fill",
                "behaviors": [{ "type": "open_url", "default_url": dashboard_url }],
            }));
        }

        let mut header = json!({
            "template": template,
            "title": { "tag": "plain_text", "content": title },
        });
        if !tag_text.is_empty() {
            header["text_tag_list"] = json!([{
                "tag": "text_tag",
                "text": { "tag": "plain_text", "content": tag_text },
                "color": tag_color,
            }]);
        }

        json!({
            "schema": "2.0",
            "config": { "wide_screen_mode": true, "update_multi": true },
            "header": header,
            "body": { "elements": elements },
        })
    }

    pub async fn send_card(&self, card: Value) -> Value {
        if !self.is_configured() {
            return json!({ "ok": false, "skipped": true, "reason": "Feishu not configured" });
        }
        let res = self.send_card_inner(&card).await;
        match res {
            Ok(msg_id) => {
                self.total_sent.fetch_add(1, Ordering::Relaxed);
                let mut g = self.cache.lock();
                g.last_sent_at = format_cst_time(now_unix_ms());
                g.last_error.clear();
                json!({ "ok": true, "messageId": msg_id })
            }
            Err(err) => {
                self.total_errors.fetch_add(1, Ordering::Relaxed);
                let msg = err.to_string();
                self.cache.lock().last_error = msg.clone();
                json!({ "ok": false, "error": msg })
            }
        }
    }

    async fn send_card_inner(&self, card: &Value) -> Result<String> {
        let cfg_snap = self.cfg.read().clone();
        if !cfg_snap.app_id.is_empty()
            && !cfg_snap.app_secret.is_empty()
            && (!cfg_snap.group_chat_id.is_empty() || !cfg_snap.receive_id.is_empty())
        {
            let token = self.get_tenant_token().await?;
            let (target_id, id_type) = if !cfg_snap.group_chat_id.is_empty() {
                (cfg_snap.group_chat_id.as_str(), "chat_id")
            } else {
                (cfg_snap.receive_id.as_str(), cfg_snap.receive_id_type.as_str())
            };
            let url = format!(
                "https://open.feishu.cn/open-apis/im/v1/messages?receive_id_type={}",
                id_type
            );
            let resp = self
                .http
                .post(&url)
                .timeout(Duration::from_secs(12))
                .bearer_auth(token)
                .json(&json!({
                    "receive_id": target_id,
                    "msg_type": "interactive",
                    "content": serde_json::to_string(card)?,
                }))
                .send()
                .await?;
            let data: Value = resp.json().await?;
            if data.get("code").and_then(|v| v.as_i64()) != Some(0) {
                return Err(anyhow!("Feishu IM send failed: {}", data));
            }
            let mid = data
                .pointer("/data/message_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            return Ok(mid);
        }

        if !cfg_snap.webhook_url.is_empty() {
            let resp = self
                .http
                .post(&cfg_snap.webhook_url)
                .timeout(Duration::from_secs(12))
                .json(&json!({
                    "msg_type": "interactive",
                    "card": card,
                }))
                .send()
                .await?;
            let data: Value = resp.json().await?;
            let code = data.get("code").or_else(|| data.get("StatusCode")).and_then(|v| v.as_i64()).unwrap_or(0);
            if code != 0 {
                return Err(anyhow!("Feishu webhook failed: {}", data));
            }
            return Ok(String::new());
        }

        Err(anyhow!("Feishu not configured"))
    }
}
