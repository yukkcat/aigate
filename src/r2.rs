use crate::config::{is_private_or_local_host, AppConfig};
use crate::media::{decode_base64_flexible, resolve_mime_and_ext};
use anyhow::{anyhow, Result};
use axum::body::Body;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::Utc;
use hmac::{Hmac, Mac};
use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::SeekFrom;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use url::Url;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
pub const S3_MULTIPART_CHUNK_BYTES: usize = 8 * 1024 * 1024; // 8MB part buffer (>= 5MB S3 minimum, <=8MB uses single PUT)
const LOCAL_STREAM_READ_CHUNK: usize = 64 * 1024; // 64KB zero-OOM local Range stream buffer
const INGEST_CACHE_MAX_ENTRIES: usize = 4_096;
const INGEST_CACHE_TTL_SEC: i64 = 20 * 3_600; // 20h cache inside 24h R2 lifecycle

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestedMediaMeta {
    pub url: String,
    pub mime_type: String,
    pub bytes: u64,
    pub rehosted: bool,
    pub trusted_cdn: bool,
}

#[derive(Clone)]
pub struct MediaStorage {
    cfg: Arc<AppConfig>,
    http: Client,
    ingest_cache: Arc<Mutex<HashMap<String, (i64, IngestedMediaMeta)>>>,
    ingest_inflight: Arc<Mutex<HashSet<String>>>,
}

impl MediaStorage {
    pub fn new(cfg: Arc<AppConfig>, http: Client) -> Self {
        Self {
            cfg,
            http,
            ingest_cache: Arc::new(Mutex::new(HashMap::new())),
            ingest_inflight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn lookup_cached_ingest(&self, raw_url: &str) -> Option<IngestedMediaMeta> {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return None;
        }
        let now_sec = Utc::now().timestamp();
        let guard = self.ingest_cache.lock();
        guard
            .get(trimmed)
            .and_then(|(exp, meta)| if *exp > now_sec { Some(meta.clone()) } else { None })
    }

    pub fn try_claim_background_ingest(&self, raw_url: &str) -> bool {
        let trimmed = raw_url.trim();
        !trimmed.is_empty() && self.ingest_inflight.lock().insert(trimmed.to_string())
    }

    pub fn finish_background_ingest(&self, raw_url: &str) {
        let trimmed = raw_url.trim();
        if !trimmed.is_empty() {
            self.ingest_inflight.lock().remove(trimmed);
        }
    }

    pub fn spawn_local_media_sweeper(&self) {
        let storage = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1800));
            loop {
                interval.tick().await;
                let ttl_h = storage.cfg.local_media_ttl_hours();
                if ttl_h == 0 {
                    continue;
                }
                let _ = storage
                    .sweep_expired_local_media(std::time::Duration::from_secs(ttl_h * 3600))
                    .await;
            }
        });
    }

    pub async fn sweep_expired_local_media(&self, ttl: std::time::Duration) -> Result<usize> {
        let root = self.local_path("media", "");
        if !root.exists() {
            return Ok(0);
        }
        sweep_media_tree(&root, ttl, 0).await
    }

    pub fn make_object_key(ext: &str) -> String {
        let day = Utc::now().format("%Y-%m-%d");
        let id = Uuid::new_v4().simple();
        format!("{}/{}.{}", day, id, ext)
    }

    pub fn make_prefixed_object_key(prefix: &str, ext: &str) -> String {
        let day = Utc::now().format("%Y-%m-%d");
        let id = Uuid::new_v4().simple();
        if prefix.trim().is_empty() {
            format!("{}/{}.{}", day, id, ext)
        } else {
            format!("{}/{}/{}.{}", prefix.trim_matches('/'), day, id, ext)
        }
    }

    pub fn is_valid_media_key(key: &str) -> bool {
        if key.is_empty() || key.contains("..") || key.starts_with('/') {
            return false;
        }
        let parts: Vec<&str> = key.split('/').collect();
        let (date_seg, file_seg) = match parts.as_slice() {
            [d, f] => (*d, *f),
            [p, d, f] if !p.is_empty() && p.len() <= 16 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') => (*d, *f),
            _ => return false,
        };
        if date_seg.len() != 10 || date_seg.as_bytes()[4] != b'-' || date_seg.as_bytes()[7] != b'-' {
            return false;
        }
        let Some((hex_id, ext)) = file_seg.split_once('.') else {
            return false;
        };
        hex_id.len() == 32
            && hex_id.chars().all(|c| c.is_ascii_hexdigit())
            && (2..=5).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
    }

    fn local_path(&self, bucket: &str, key: &str) -> PathBuf {
        let safe_bucket = if bucket.is_empty() { "media" } else { bucket };
        self.cfg.local_storage_dir.join(safe_bucket).join(key)
    }

    pub async fn put_media_object(&self, key: &str, bytes: Bytes, content_type: &str) -> Result<()> {
        let r2 = self.cfg.active_r2();
        if r2.is_media_configured() {
            self.s3_put_with(&r2, &r2.media_bucket, key, bytes, content_type, "public, max-age=86400, immutable")
                .await
        } else {
            let p = self.local_path("media", key);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).await?;
            }
            fs::write(&p, &bytes).await?;
            Ok(())
        }
    }

    pub async fn get_media_bytes_direct(&self, key: &str) -> Result<Option<(Bytes, String)>> {
        if !Self::is_valid_media_key(key) {
            return Ok(None);
        }
        let (_, ext) = key.rsplit_once('.').unwrap_or(("", "bin"));
        let default_mime = crate::media::mime_by_ext(ext).unwrap_or("application/octet-stream").to_string();
        let r2 = self.cfg.active_r2();
        if r2.is_media_configured() {
            let resp = self.s3_get_or_head("GET", &r2.media_bucket, key, None).await?;
            if resp.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !resp.status().is_success() {
                return Err(anyhow!("R2 GET {} returned {}", key, resp.status()));
            }
            let ct = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or(&default_mime)
                .to_string();
            let data = resp.bytes().await?;
            Ok(Some((data, ct)))
        } else {
            let p = self.local_path("media", key);
            if !p.exists() {
                return Ok(None);
            }
            let data = Bytes::from(fs::read(&p).await?);
            Ok(Some((data, default_mime)))
        }
    }

    pub async fn store_generated_image(
        &self,
        img_bytes: Bytes,
        hint_mime: &str,
        folder_prefix: &str,
        fallback_public_origin: &str,
    ) -> Result<String> {
        let sample_len = img_bytes.len().min(64);
        let (mime, ext) = resolve_mime_and_ext(hint_mime, "", &img_bytes[..sample_len]);
        let final_mime = if mime == "application/octet-stream" { "image/png" } else { &mime };
        let final_ext = if ext == "bin" { "png" } else { &ext };

        let r2 = self.cfg.active_r2();
        let pub_img = self.cfg.active_public_image_origin();
        if r2.is_image_configured() && !pub_img.is_empty() {
            let key = Self::make_prefixed_object_key(folder_prefix, final_ext);
            self.s3_put_with(
                &r2,
                &r2.image_bucket,
                &key,
                img_bytes,
                final_mime,
                "public, max-age=86400, immutable",
            )
            .await?;
            return Ok(format!("{}/{}", pub_img, key));
        }

        let key = Self::make_prefixed_object_key(folder_prefix, final_ext);
        self.put_media_object(&key, img_bytes, final_mime).await?;
        let pub_media = self.cfg.active_public_media_origin();
        let base = if !fallback_public_origin.trim().is_empty() {
            fallback_public_origin.trim_end_matches('/')
        } else {
            pub_media.as_str()
        };
        Ok(format!("{}/f/{}", base, key))
    }

    pub async fn serve_media_http(&self, method_is_head: bool, key: &str, req_headers: &HeaderMap) -> Response {
        if !Self::is_valid_media_key(key) {
            return (StatusCode::NOT_FOUND, "Not Found").into_response();
        }
        let range_hdr = if req_headers.contains_key(header::IF_RANGE) {
            None
        } else {
            req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()).map(|s| s.to_string())
        };

        let r2 = self.cfg.active_r2();
        if r2.is_media_configured() {
            let method = if method_is_head { "HEAD" } else { "GET" };
            let r2_resp = match self
                .s3_get_or_head(method, &r2.media_bucket, key, range_hdr.as_deref())
                .await
            {
                Ok(r) => r,
                Err(_) => return (StatusCode::BAD_GATEWAY, "Storage upstream error").into_response(),
            };
            let st = StatusCode::from_u16(r2_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if st == StatusCode::NOT_FOUND {
                return (StatusCode::NOT_FOUND, "Not Found").into_response();
            }
            let mut builder = Response::builder()
                .status(st)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CACHE_CONTROL, "public, max-age=86400, immutable");
            for hn in [
                reqwest::header::CONTENT_TYPE,
                reqwest::header::CONTENT_LENGTH,
                reqwest::header::CONTENT_RANGE,
                reqwest::header::ETAG,
            ] {
                if let Some(hv) = r2_resp.headers().get(&hn) {
                    if let Ok(s) = hv.to_str() {
                        builder = builder.header(hn.as_str(), s);
                    }
                }
            }
            if method_is_head {
                return builder.body(Body::empty()).unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            let stream = r2_resp.bytes_stream();
            return builder
                .body(Body::from_stream(stream))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
        }

        // Local disk fallback with zero-OOM 64KB chunked streaming & full Range (206 / 416) support
        let p = self.local_path("media", key);
        let Ok(meta) = fs::metadata(&p).await else {
            return (StatusCode::NOT_FOUND, "Not Found").into_response();
        };
        if !meta.is_file() {
            return (StatusCode::NOT_FOUND, "Not Found").into_response();
        }
        let total_len_u64 = meta.len();
        let total_len = total_len_u64 as usize;
        let (_, ext) = key.rsplit_once('.').unwrap_or(("", "bin"));
        let ct = crate::media::mime_by_ext(ext).unwrap_or("application/octet-stream");
        let etag = format!("\"{:x}-{}\"", total_len_u64, key.len());

        let (status, start_pos, send_len, content_range_hdr) = if let Some(rng) = range_hdr {
            if let Some((start, end)) = parse_byte_range(&rng, total_len) {
                let len = (end - start + 1) as u64;
                (
                    StatusCode::PARTIAL_CONTENT,
                    start as u64,
                    len,
                    Some(format!("bytes {}-{}/{}", start, end, total_len_u64)),
                )
            } else {
                return crate::relay::finalize_response(
                    Response::builder()
                        .status(StatusCode::RANGE_NOT_SATISFIABLE)
                        .header(header::CONTENT_RANGE, format!("bytes */{}", total_len_u64)),
                    Body::from("Range Not Satisfiable"),
                );
            }
        } else {
            (StatusCode::OK, 0u64, total_len_u64, None)
        };

        let mut builder = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, ct)
            .header(header::ETAG, etag)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CACHE_CONTROL, "public, max-age=86400, immutable")
            .header(header::CONTENT_LENGTH, send_len.to_string());
        if let Some(cr) = content_range_hdr {
            builder = builder.header(header::CONTENT_RANGE, cr);
        }
        if method_is_head || send_len == 0 {
            return crate::relay::finalize_response(builder, Body::empty());
        }

        let Ok(mut file) = fs::File::open(&p).await else {
            return (StatusCode::NOT_FOUND, "Not Found").into_response();
        };
        if start_pos > 0 && file.seek(SeekFrom::Start(start_pos)).await.is_err() {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Seek error").into_response();
        }

        let stream = futures_util::stream::unfold((file, send_len), |(mut f, rem)| async move {
            if rem == 0 {
                return None;
            }
            let to_read = (rem as usize).min(LOCAL_STREAM_READ_CHUNK);
            let mut buf = vec![0u8; to_read];
            match f.read(&mut buf).await {
                Ok(0) | Err(_) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (f, rem.saturating_sub(n as u64))))
                }
            }
        });
        crate::relay::finalize_response(builder, Body::from_stream(stream))
    }

    pub async fn serve_ingested_url_http(
        &self,
        ingested_url: &str,
        method_is_head: bool,
        req_headers: &HeaderMap,
    ) -> Option<Response> {
        let u = ingested_url.trim();
        if let Some((_, tail)) = u.split_once("/f/") {
            let key = tail.split('?').next().unwrap_or(tail);
            if Self::is_valid_media_key(key) {
                return Some(self.serve_media_http(method_is_head, key, req_headers).await);
            }
        }
        let r2 = self.cfg.active_r2();
        let pub_img = self.cfg.active_public_image_origin();
        if r2.is_image_configured() && !pub_img.is_empty() {
            let img_base = pub_img.trim_end_matches('/');
            if let Some(rest) = u.strip_prefix(img_base) {
                let key = rest.trim_start_matches('/').split('?').next().unwrap_or("");
                if Self::is_valid_media_key(key) {
                    let range_hdr = if req_headers.contains_key(header::IF_RANGE) {
                        None
                    } else {
                        req_headers
                            .get(header::RANGE)
                            .and_then(|v| v.to_str().ok())
                            .map(|s| s.to_string())
                    };
                    let method = if method_is_head { "HEAD" } else { "GET" };
                    let r2_resp = self
                        .s3_get_or_head(method, &r2.image_bucket, key, range_hdr.as_deref())
                        .await
                        .ok()?;
                    let st = StatusCode::from_u16(r2_resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                    if st == StatusCode::NOT_FOUND {
                        return None;
                    }
                    let mut builder = Response::builder()
                        .status(st)
                        .header(header::ACCEPT_RANGES, "bytes")
                        .header(header::CACHE_CONTROL, "public, max-age=86400, immutable");
                    for hn in [
                        reqwest::header::CONTENT_TYPE,
                        reqwest::header::CONTENT_LENGTH,
                        reqwest::header::CONTENT_RANGE,
                        reqwest::header::ETAG,
                    ] {
                        if let Some(hv) = r2_resp.headers().get(&hn) {
                            if let Ok(s) = hv.to_str() {
                                builder = builder.header(hn.as_str(), s);
                            }
                        }
                    }
                    if method_is_head {
                        return builder.body(Body::empty()).ok();
                    }
                    return builder.body(Body::from_stream(r2_resp.bytes_stream())).ok();
                }
            }
        }
        None
    }

    pub fn is_already_own_media_url(&self, raw_url: &str) -> bool {
        let u = raw_url.trim();
        if u.is_empty() {
            return false;
        }
        let pub_media = self.cfg.active_public_media_origin();
        if !pub_media.is_empty() && u.starts_with(pub_media.trim_end_matches('/')) {
            return true;
        }
        let pub_img = self.cfg.active_public_image_origin();
        if !pub_img.is_empty() && u.starts_with(pub_img.trim_end_matches('/')) {
            return true;
        }
        false
    }

    /// Streams an external video, audio, or image URL directly into 24h R2 (via single PUT for `<=8MB`
    /// or S3 Multipart Upload in 8MB chunks for `>8MB`) or local TTL storage, returning a clean anonymized URL.
    pub async fn ingest_external_media_url(
        &self,
        raw_url: &str,
        folder_hint: &str,
        extra_headers: Option<&HashMap<String, String>>,
        skip_trusted_cdns: bool,
        fallback_public_origin: &str,
    ) -> Result<IngestedMediaMeta> {
        let trimmed = raw_url.trim();
        let parsed = Url::parse(trimmed).map_err(|_| anyhow!("Invalid media URL"))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(anyhow!("Unsupported media URL scheme"));
        }
        let host = parsed.host_str().unwrap_or("");
        if host.is_empty() {
            return Err(anyhow!("Missing host in media URL"));
        }

        if self.is_already_own_media_url(trimmed) {
            return Ok(IngestedMediaMeta {
                url: trimmed.to_string(),
                mime_type: String::new(),
                bytes: 0,
                rehosted: false,
                trusted_cdn: true,
            });
        }

        if skip_trusted_cdns && self.cfg.is_trusted_cdn_host(host) {
            return Ok(IngestedMediaMeta {
                url: trimmed.to_string(),
                mime_type: String::new(),
                bytes: 0,
                rehosted: false,
                trusted_cdn: true,
            });
        }

        let is_configured_upstream = self.cfg.has_trusted_origin_prefix(trimmed);
        if !is_configured_upstream && is_private_or_local_host(host) {
            return Err(anyhow!("Disallowed private or local media URL host"));
        }

        let now_sec = Utc::now().timestamp();
        {
            let guard = self.ingest_cache.lock();
            if let Some((exp, cached)) = guard.get(trimmed) {
                if *exp > now_sec {
                    return Ok(cached.clone());
                }
            }
        }

        let max_bytes = self.cfg.max_video_ingest_bytes();
        let url_filename = parsed
            .path_segments()
            .and_then(|s| s.last())
            .unwrap_or("")
            .to_string();

        let mut rb = self
            .http
            .get(parsed)
            .timeout(Duration::from_secs(300))
            .header(
                "User-Agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            )
            .header("Accept", "video/*,audio/*,image/*,application/octet-stream,*/*;q=0.8");
        if let Some(hdrs) = extra_headers {
            for (hk, hv) in hdrs {
                let lk = hk.trim().to_ascii_lowercase();
                if !lk.is_empty() && !matches!(lk.as_str(), "host" | "connection" | "content-length") {
                    rb = rb.header(hk.trim(), hv.trim());
                }
            }
        }

        let mut resp = rb.send().await.map_err(|e| anyhow!("Upstream media fetch error: {}", e))?;
        let final_host = resp.url().host_str().unwrap_or("");
        if !is_configured_upstream && is_private_or_local_host(final_host) {
            return Err(anyhow!("Disallowed redirect to private or local host"));
        }
        if !resp.status().is_success() {
            return Err(anyhow!("Upstream media URL returned HTTP {}", resp.status().as_u16()));
        }
        if let Some(cl) = resp.content_length() {
            if cl == 0 {
                return Err(anyhow!("Upstream media body is empty"));
            }
            if cl > max_bytes {
                return Err(anyhow!("Upstream media exceeds max allowed size ({} bytes > {} bytes)", cl, max_bytes));
            }
        }

        let resp_ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if resp_ct.to_ascii_lowercase().contains("json") {
            return Err(anyhow!("Upstream returned JSON payload instead of binary media"));
        }

        // Peek up to 64KB to sniff magic bytes before choosing extension & folder
        let mut peek_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
        let mut pending_overflow: Option<Bytes> = None;
        while peek_buf.len() < 512 {
            match resp.chunk().await.map_err(|e| anyhow!("Media stream read error: {}", e))? {
                Some(chunk) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let take = chunk.len().min((64 * 1024) - peek_buf.len());
                    peek_buf.extend_from_slice(&chunk[..take]);
                    if take < chunk.len() {
                        pending_overflow = Some(chunk.slice(take..));
                        break;
                    }
                }
                None => break,
            }
        }
        if peek_buf.is_empty() {
            return Err(anyhow!("Upstream media stream is empty"));
        }

        let (sniff_mime, sniff_ext) = resolve_mime_and_ext(&resp_ct, &url_filename, &peek_buf[..peek_buf.len().min(256)]);
        let (final_mime, final_ext) = if sniff_mime == "application/octet-stream" || sniff_ext == "bin" {
            // Default unknown video-ingest binary streams to video/mp4 when folder_hint is vid
            if folder_hint.trim().eq_ignore_ascii_case("vid") {
                ("video/mp4".to_string(), "mp4".to_string())
            } else {
                (sniff_mime, sniff_ext)
            }
        } else {
            (sniff_mime, sniff_ext)
        };

        let clean_folder: String = folder_hint
            .trim()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(12)
            .collect();
        let chosen_folder = if !clean_folder.is_empty() {
            clean_folder
        } else if final_mime.starts_with("video/") {
            "vid".to_string()
        } else if final_mime.starts_with("audio/") {
            "aud".to_string()
        } else if final_mime == "application/pdf" {
            "doc".to_string()
        } else {
            "img".to_string()
        };

        let key = Self::make_prefixed_object_key(&chosen_folder, &final_ext);
        let cache_ctrl = "public, max-age=86400, immutable";
        let pub_media = self.cfg.active_public_media_origin();
        let pub_img = self.cfg.active_public_image_origin();
        let r2 = self.cfg.active_r2();
        let base_pub = if !fallback_public_origin.trim().is_empty() {
            fallback_public_origin.trim_end_matches('/').to_string()
        } else {
            pub_media.trim_end_matches('/').to_string()
        };

        let (public_url, total_bytes) = if r2.is_image_configured() && !pub_img.is_empty() {
            let written = self
                .s3_put_stream_response(
                    &r2.image_bucket,
                    &key,
                    &final_mime,
                    cache_ctrl,
                    peek_buf,
                    pending_overflow,
                    &mut resp,
                    max_bytes,
                )
                .await?;
            (format!("{}/{}", pub_img.trim_end_matches('/'), key), written)
        } else if r2.is_media_configured() {
            let written = self
                .s3_put_stream_response(
                    &r2.media_bucket,
                    &key,
                    &final_mime,
                    cache_ctrl,
                    peek_buf,
                    pending_overflow,
                    &mut resp,
                    max_bytes,
                )
                .await?;
            (format!("{}/f/{}", base_pub, key), written)
        } else {
            let dst = self.local_path("media", &key);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).await?;
            }
            let tmp = dst.with_extension(format!("{}.tmp.{}", final_ext, Uuid::new_v4().simple()));
            let mut total = 0u64;
            let write_res: Result<()> = async {
                let mut f = fs::File::create(&tmp).await?;
                total += peek_buf.len() as u64;
                if total > max_bytes {
                    return Err(anyhow!("Media stream exceeded max size limit"));
                }
                f.write_all(&peek_buf).await?;
                if let Some(ov) = pending_overflow {
                    total += ov.len() as u64;
                    if total > max_bytes {
                        return Err(anyhow!("Media stream exceeded max size limit"));
                    }
                    f.write_all(&ov).await?;
                }
                while let Some(chunk) = resp.chunk().await.map_err(|e| anyhow!("Media stream error: {}", e))? {
                    if chunk.is_empty() {
                        continue;
                    }
                    total += chunk.len() as u64;
                    if total > max_bytes {
                        return Err(anyhow!("Media stream exceeded max size limit ({} bytes)", max_bytes));
                    }
                    f.write_all(&chunk).await?;
                }
                f.flush().await?;
                Ok(())
            }
            .await;
            if let Err(e) = write_res {
                let _ = fs::remove_file(&tmp).await;
                return Err(e);
            }
            if let Err(e) = fs::rename(&tmp, &dst).await {
                let _ = fs::remove_file(&tmp).await;
                return Err(e.into());
            }
            (format!("{}/f/{}", base_pub, key), total)
        };

        let result_meta = IngestedMediaMeta {
            url: public_url,
            mime_type: final_mime,
            bytes: total_bytes,
            rehosted: true,
            trusted_cdn: false,
        };
        {
            let mut guard = self.ingest_cache.lock();
            if guard.len() >= INGEST_CACHE_MAX_ENTRIES {
                guard.retain(|_, (exp, _)| *exp > now_sec);
                if guard.len() >= INGEST_CACHE_MAX_ENTRIES {
                    if let Some(first_k) = guard.keys().next().cloned() {
                        guard.remove(&first_k);
                    }
                }
            }
            guard.insert(trimmed.to_string(), (now_sec + INGEST_CACHE_TTL_SEC, result_meta.clone()));
        }
        Ok(result_meta)
    }

    pub fn materialize_node<'a>(
        &'a self,
        node: &'a Value,
        part_map: &'a HashMap<String, String>,
        public_origin: &'a str,
        uploaded_count: &'a mut usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + 'a>> {
        Box::pin(async move {
            match node {
                Value::String(s) => {
                    let brand_part_pfx = self.cfg.part_token_prefix();
                    if let Some(part_name) = strip_part_placeholder(s, &brand_part_pfx) {
                        let mapped = part_map
                            .get(part_name)
                            .ok_or_else(|| anyhow!("Missing uploaded file part: {}", part_name))?;
                        return Ok(Value::String(mapped.clone()));
                    }
                    let brand_b64_pfx = self.cfg.b64_token_prefix();
                    if let Some(rest) = strip_b64_placeholder(s, &brand_b64_pfx) {
                        let (hint_mime, raw_b64) = match rest.split_once(':') {
                            Some((m, b)) => (m, b),
                            None => ("", rest),
                        };
                        let decoded = decode_base64_flexible(raw_b64)?;
                        let sample = &decoded[..decoded.len().min(256)];
                        let (mime, ext) = resolve_mime_and_ext(hint_mime, "", sample);
                        let key = Self::make_object_key(&ext);
                        self.put_media_object(&key, Bytes::from(decoded), &mime).await?;
                        *uploaded_count += 1;
                        return Ok(Value::String(format!("{}/f/{}", public_origin.trim_end_matches('/'), key)));
                    }
                    if s.len() > 16 && (s.starts_with("data:") || s.starts_with("DATA:")) {
                        let head_check = &s[..s.len().min(256)].to_ascii_lowercase();
                        if let Some(semi_idx) = head_check.find(";base64,") {
                            if semi_idx > 4 {
                                let raw_mime = s[5..semi_idx].split(';').next().unwrap_or("").trim();
                                let decoded = decode_base64_flexible(&s[semi_idx + 8..])?;
                                let sample = &decoded[..decoded.len().min(256)];
                                let (mime, ext) = resolve_mime_and_ext(raw_mime, "", sample);
                                let key = Self::make_object_key(&ext);
                                self.put_media_object(&key, Bytes::from(decoded), &mime).await?;
                                *uploaded_count += 1;
                                return Ok(Value::String(format!("{}/f/{}", public_origin.trim_end_matches('/'), key)));
                            }
                        }
                    }
                    Ok(Value::String(s.clone()))
                }
                Value::Array(arr) => {
                    let mut out = Vec::with_capacity(arr.len());
                    for item in arr {
                        out.push(self.materialize_node(item, part_map, public_origin, uploaded_count).await?);
                    }
                    Ok(Value::Array(out))
                }
                Value::Object(map) => {
                    let mut out = serde_json::Map::with_capacity(map.len());
                    for (k, v) in map {
                        out.insert(
                            k.clone(),
                            self.materialize_node(v, part_map, public_origin, uploaded_count).await?,
                        );
                    }
                    Ok(Value::Object(out))
                }
                other => Ok(other.clone()),
            }
        })
    }

    async fn s3_put(&self, bucket: &str, key: &str, body: Bytes, content_type: &str, cache_control: &str) -> Result<()> {
        let r2 = self.cfg.active_r2();
        self.s3_put_with(&r2, bucket, key, body, content_type, cache_control).await
    }

    async fn s3_put_with(
        &self,
        r2: &crate::config::R2Config,
        bucket: &str,
        key: &str,
        body: Bytes,
        content_type: &str,
        cache_control: &str,
    ) -> Result<()> {
        let payload_hash = hex::encode(Sha256::digest(&body));
        let url_str = format!(
            "{}/{}/{}",
            r2.endpoint.trim_end_matches('/'),
            encode_uri_component(bucket),
            encode_s3_key(key)
        );
        let parsed_url = Url::parse(&url_str)?;
        let host = parsed_url
            .host_str()
            .ok_or_else(|| anyhow!("Missing host in R2 endpoint"))?
            .to_string();
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let headers_to_sign = vec![
            ("cache-control".to_string(), cache_control.to_string()),
            ("content-type".to_string(), content_type.to_string()),
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];

        let auth = sign_aws_v4(
            "PUT",
            parsed_url.path(),
            "",
            &headers_to_sign,
            &payload_hash,
            &date_stamp,
            &amz_date,
            &r2.region,
            &r2.access_key_id,
            &r2.secret_access_key,
        );

        let resp = self
            .http
            .put(url_str)
            .timeout(Duration::from_secs(20))
            .header("Cache-Control", cache_control)
            .header("Content-Type", content_type)
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", amz_date)
            .header("Authorization", auth)
            .body(body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(anyhow!("S3/R2 PUT failed ({}): {}", st, &txt[..txt.len().min(240)]));
        }
        Ok(())
    }

    async fn s3_delete_with(&self, r2: &crate::config::R2Config, bucket: &str, key: &str) -> Result<()> {
        let url_str = format!(
            "{}/{}/{}",
            r2.endpoint.trim_end_matches('/'),
            encode_uri_component(bucket),
            encode_s3_key(key)
        );
        let parsed_url = Url::parse(&url_str)?;
        let host = parsed_url
            .host_str()
            .ok_or_else(|| anyhow!("Missing host in R2 endpoint"))?
            .to_string();
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();
        let headers_to_sign = vec![
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), EMPTY_SHA256.to_string()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];
        let auth = sign_aws_v4(
            "DELETE",
            parsed_url.path(),
            "",
            &headers_to_sign,
            EMPTY_SHA256,
            &date_stamp,
            &amz_date,
            &r2.region,
            &r2.access_key_id,
            &r2.secret_access_key,
        );
        let _ = self
            .http
            .delete(url_str)
            .timeout(Duration::from_secs(15))
            .header("x-amz-content-sha256", EMPTY_SHA256)
            .header("x-amz-date", amz_date)
            .header("Authorization", auth)
            .send()
            .await;
        Ok(())
    }

    pub async fn probe_storage_write(&self, r2_override: Option<&crate::config::R2Config>) -> Result<(String, String)> {
        let r2 = r2_override.cloned().unwrap_or_else(|| self.cfg.active_r2());
        if r2.is_image_configured() || r2.is_media_configured() {
            let bucket = if !r2.image_bucket.is_empty() {
                r2.image_bucket.clone()
            } else {
                r2.media_bucket.clone()
            };
            let probe_key = format!("_healthcheck/aigate-probe-{}.txt", &Uuid::new_v4().simple().to_string()[..12]);
            self.s3_put_with(&r2, &bucket, &probe_key, Bytes::from_static(b"aigate-ok"), "text/plain", "no-store")
                .await?;
            let _ = self.s3_delete_with(&r2, &bucket, &probe_key).await;
            return Ok(("r2".to_string(), bucket));
        }
        let probe_file = self
            .local_path("media", &format!(".probe-{}", &Uuid::new_v4().simple().to_string()[..12]));
        if let Some(parent) = probe_file.parent() {
            fs::create_dir_all(parent).await?;
        }
        fs::write(&probe_file, b"aigate-ok").await?;
        let _ = fs::remove_file(&probe_file).await;
        Ok(("local".to_string(), self.cfg.local_storage_dir.display().to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn s3_put_stream_response(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: &str,
        initial_bytes: Vec<u8>,
        overflow: Option<Bytes>,
        resp: &mut reqwest::Response,
        max_bytes: u64,
    ) -> Result<u64> {
        let mut total_bytes = 0u64;
        let mut part_buf = Vec::with_capacity(S3_MULTIPART_CHUNK_BYTES);
        let mut upload_id: Option<String> = None;
        let mut completed_parts: Vec<(usize, String)> = Vec::new();
        let mut part_num = 1usize;

        let push_slice = |src: &[u8], buf: &mut Vec<u8>, tot: &mut u64| -> Result<Vec<Bytes>> {
            *tot += src.len() as u64;
            if *tot > max_bytes {
                return Err(anyhow!("Media stream exceeded max size limit ({} bytes)", max_bytes));
            }
            let mut full_chunks = Vec::new();
            let mut offset = 0usize;
            while offset < src.len() {
                let space = S3_MULTIPART_CHUNK_BYTES - buf.len();
                let take = space.min(src.len() - offset);
                buf.extend_from_slice(&src[offset..offset + take]);
                offset += take;
                if buf.len() == S3_MULTIPART_CHUNK_BYTES {
                    let ready = std::mem::replace(buf, Vec::with_capacity(S3_MULTIPART_CHUNK_BYTES));
                    full_chunks.push(Bytes::from(ready));
                }
            }
            Ok(full_chunks)
        };

        let mut pending_full = push_slice(&initial_bytes, &mut part_buf, &mut total_bytes)?;
        if let Some(ov) = overflow {
            pending_full.extend(push_slice(&ov, &mut part_buf, &mut total_bytes)?);
        }

        let stream_res: Result<()> = async {
            for full_part in pending_full.drain(..) {
                let uid = match &upload_id {
                    Some(u) => u.clone(),
                    None => {
                        let created = self.s3_create_multipart_upload(bucket, key, content_type, cache_control).await?;
                        upload_id = Some(created.clone());
                        created
                    }
                };
                let etag = self.s3_upload_part(bucket, key, &uid, part_num, full_part).await?;
                completed_parts.push((part_num, etag));
                part_num += 1;
            }

            while let Some(chunk) = resp.chunk().await.map_err(|e| anyhow!("Upstream media stream interrupted: {}", e))? {
                if chunk.is_empty() {
                    continue;
                }
                let ready_parts = push_slice(&chunk, &mut part_buf, &mut total_bytes)?;
                for full_part in ready_parts {
                    let uid = match &upload_id {
                        Some(u) => u.clone(),
                        None => {
                            let created = self.s3_create_multipart_upload(bucket, key, content_type, cache_control).await?;
                            upload_id = Some(created.clone());
                            created
                        }
                    };
                    let etag = self.s3_upload_part(bucket, key, &uid, part_num, full_part).await?;
                    completed_parts.push((part_num, etag));
                    part_num += 1;
                }
            }

            if let Some(uid) = &upload_id {
                if !part_buf.is_empty() || completed_parts.is_empty() {
                    let tail_bytes = Bytes::from(std::mem::take(&mut part_buf));
                    let etag = self.s3_upload_part(bucket, key, uid, part_num, tail_bytes).await?;
                    completed_parts.push((part_num, etag));
                }
                self.s3_complete_multipart_upload(bucket, key, uid, &completed_parts).await?;
            } else {
                self.s3_put(bucket, key, Bytes::from(part_buf), content_type, cache_control).await?;
            }
            Ok(())
        }
        .await;

        if let Err(e) = stream_res {
            if let Some(uid) = &upload_id {
                let _ = self.s3_abort_multipart_upload(bucket, key, uid).await;
            }
            return Err(e);
        }
        Ok(total_bytes)
    }

    async fn s3_create_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
        cache_control: &str,
    ) -> Result<String> {
        let r2 = self.cfg.active_r2();
        let base_path = format!("/{}/{}", encode_uri_component(bucket), encode_s3_key(key));
        let url_str = format!("{}{}?uploads", r2.endpoint.trim_end_matches('/'), base_path);
        let parsed_url = Url::parse(&url_str)?;
        let host = parsed_url
            .host_str()
            .ok_or_else(|| anyhow!("Missing host in R2 endpoint"))?
            .to_string();
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let headers_to_sign = vec![
            ("cache-control".to_string(), cache_control.to_string()),
            ("content-type".to_string(), content_type.to_string()),
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), EMPTY_SHA256.to_string()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];

        let auth = sign_aws_v4(
            "POST",
            parsed_url.path(),
            "uploads=",
            &headers_to_sign,
            EMPTY_SHA256,
            &date_stamp,
            &amz_date,
            &r2.region,
            &r2.access_key_id,
            &r2.secret_access_key,
        );

        let resp = self
            .http
            .post(url_str)
            .header("Cache-Control", cache_control)
            .header("Content-Type", content_type)
            .header("x-amz-content-sha256", EMPTY_SHA256)
            .header("x-amz-date", amz_date)
            .header("Authorization", auth)
            .send()
            .await?;
        let st = resp.status();
        let xml = resp.text().await.unwrap_or_default();
        if !st.is_success() {
            return Err(anyhow!("R2 CreateMultipartUpload failed ({}): {}", st, &xml[..xml.len().min(240)]));
        }
        extract_xml_tag(&xml, "UploadId")
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Missing UploadId in R2 CreateMultipartUpload response"))
    }

    async fn s3_upload_part(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part_number: usize,
        body: Bytes,
    ) -> Result<String> {
        let r2 = self.cfg.active_r2();
        let payload_hash = hex::encode(Sha256::digest(&body));
        let base_path = format!("/{}/{}", encode_uri_component(bucket), encode_s3_key(key));
        let canonical_query = format!("partNumber={}&uploadId={}", part_number, encode_uri_component(upload_id));
        let url_str = format!("{}{}?{}", r2.endpoint.trim_end_matches('/'), base_path, canonical_query);
        let parsed_url = Url::parse(&url_str)?;
        let host = parsed_url
            .host_str()
            .ok_or_else(|| anyhow!("Missing host in R2 endpoint"))?
            .to_string();

        for attempt in 0..2 {
            let now = Utc::now();
            let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
            let date_stamp = now.format("%Y%m%d").to_string();
            let headers_to_sign = vec![
                ("host".to_string(), host.clone()),
                ("x-amz-content-sha256".to_string(), payload_hash.clone()),
                ("x-amz-date".to_string(), amz_date.clone()),
            ];
            let auth = sign_aws_v4(
                "PUT",
                parsed_url.path(),
                &canonical_query,
                &headers_to_sign,
                &payload_hash,
                &date_stamp,
                &amz_date,
                &r2.region,
                &r2.access_key_id,
                &r2.secret_access_key,
            );
            let res = self
                .http
                .put(&url_str)
                .timeout(Duration::from_secs(90))
                .header("x-amz-content-sha256", &payload_hash)
                .header("x-amz-date", amz_date)
                .header("Authorization", auth)
                .body(body.clone())
                .send()
                .await;
            match res {
                Ok(r) if r.status().is_success() => {
                    let etag = r
                        .headers()
                        .get(reqwest::header::ETAG)
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| anyhow!("Missing ETag header on R2 UploadPart {}", part_number))?;
                    return Ok(etag);
                }
                Ok(r) if attempt == 1 => {
                    let st = r.status();
                    let txt = r.text().await.unwrap_or_default();
                    return Err(anyhow!("R2 UploadPart {} failed ({}): {}", part_number, st, &txt[..txt.len().min(240)]));
                }
                Err(e) if attempt == 1 => {
                    return Err(anyhow!("R2 UploadPart {} network error: {}", part_number, e));
                }
                _ => {}
            }
        }
        Err(anyhow!("R2 UploadPart {} exhausted retries", part_number))
    }

    async fn s3_complete_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[(usize, String)],
    ) -> Result<()> {
        let mut xml_body = String::from("<CompleteMultipartUpload>");
        for (pnum, etag) in parts {
            let safe_etag = etag
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            xml_body.push_str(&format!(
                "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
                pnum, safe_etag
            ));
        }
        xml_body.push_str("</CompleteMultipartUpload>");
        let body_bytes = Bytes::from(xml_body);
        let payload_hash = hex::encode(Sha256::digest(&body_bytes));

        let r2 = self.cfg.active_r2();
        let base_path = format!("/{}/{}", encode_uri_component(bucket), encode_s3_key(key));
        let canonical_query = format!("uploadId={}", encode_uri_component(upload_id));
        let url_str = format!("{}{}?{}", r2.endpoint.trim_end_matches('/'), base_path, canonical_query);
        let parsed_url = Url::parse(&url_str)?;
        let host = parsed_url
            .host_str()
            .ok_or_else(|| anyhow!("Missing host in R2 endpoint"))?
            .to_string();
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let headers_to_sign = vec![
            ("content-type".to_string(), "application/xml".to_string()),
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];

        let auth = sign_aws_v4(
            "POST",
            parsed_url.path(),
            &canonical_query,
            &headers_to_sign,
            &payload_hash,
            &date_stamp,
            &amz_date,
            &r2.region,
            &r2.access_key_id,
            &r2.secret_access_key,
        );

        let resp = self
            .http
            .post(url_str)
            .header("Content-Type", "application/xml")
            .header("x-amz-content-sha256", payload_hash)
            .header("x-amz-date", amz_date)
            .header("Authorization", auth)
            .body(body_bytes)
            .send()
            .await?;
        let st = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        if !st.is_success() || txt.contains("<Error>") {
            return Err(anyhow!("R2 CompleteMultipartUpload failed ({}): {}", st, &txt[..txt.len().min(240)]));
        }
        Ok(())
    }

    async fn s3_abort_multipart_upload(&self, bucket: &str, key: &str, upload_id: &str) -> Result<()> {
        let r2 = self.cfg.active_r2();
        let base_path = format!("/{}/{}", encode_uri_component(bucket), encode_s3_key(key));
        let canonical_query = format!("uploadId={}", encode_uri_component(upload_id));
        let url_str = format!("{}{}?{}", r2.endpoint.trim_end_matches('/'), base_path, canonical_query);
        let parsed_url = Url::parse(&url_str)?;
        let host = parsed_url
            .host_str()
            .ok_or_else(|| anyhow!("Missing host in R2 endpoint"))?
            .to_string();
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let headers_to_sign = vec![
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), EMPTY_SHA256.to_string()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];
        let auth = sign_aws_v4(
            "DELETE",
            parsed_url.path(),
            &canonical_query,
            &headers_to_sign,
            EMPTY_SHA256,
            &date_stamp,
            &amz_date,
            &r2.region,
            &r2.access_key_id,
            &r2.secret_access_key,
        );
        let _ = self
            .http
            .delete(url_str)
            .header("x-amz-content-sha256", EMPTY_SHA256)
            .header("x-amz-date", amz_date)
            .header("Authorization", auth)
            .send()
            .await;
        Ok(())
    }

    async fn s3_get_or_head(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        range: Option<&str>,
    ) -> Result<reqwest::Response> {
        let r2 = self.cfg.active_r2();
        let url_str = format!(
            "{}/{}/{}",
            r2.endpoint.trim_end_matches('/'),
            encode_uri_component(bucket),
            encode_s3_key(key)
        );
        let parsed_url = Url::parse(&url_str)?;
        let host = parsed_url
            .host_str()
            .ok_or_else(|| anyhow!("Missing host in R2 endpoint"))?
            .to_string();
        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let mut headers_to_sign = vec![
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), EMPTY_SHA256.to_string()),
            ("x-amz-date".to_string(), amz_date.clone()),
        ];
        if let Some(r) = range {
            headers_to_sign.push(("range".to_string(), r.trim().to_string()));
        }
        headers_to_sign.sort_by(|a, b| a.0.cmp(&b.0));

        let auth = sign_aws_v4(
            method,
            parsed_url.path(),
            "",
            &headers_to_sign,
            EMPTY_SHA256,
            &date_stamp,
            &amz_date,
            &r2.region,
            &r2.access_key_id,
            &r2.secret_access_key,
        );

        let req_method = reqwest::Method::from_bytes(method.as_bytes())?;
        let mut req = self
            .http
            .request(req_method, url_str)
            .header("x-amz-content-sha256", EMPTY_SHA256)
            .header("x-amz-date", amz_date)
            .header("Authorization", auth);
        if let Some(r) = range {
            req = req.header("Range", r.trim());
        }
        Ok(req.send().await?)
    }
}

#[allow(clippy::too_many_arguments)]
fn sign_aws_v4(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    sorted_headers: &[(String, String)],
    payload_hash: &str,
    date_stamp: &str,
    amz_date: &str,
    region: &str,
    access_key: &str,
    secret_key: &str,
) -> String {
    let mut hdrs = sorted_headers.to_vec();
    hdrs.sort_by(|a, b| a.0.cmp(&b.0));

    let canonical_headers: String = hdrs.iter().map(|(k, v)| format!("{}:{}\n", k, v.trim())).collect();
    let signed_headers: String = hdrs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method, canonical_uri, canonical_query, canonical_headers, signed_headers, payload_hash
    );
    let cred_scope = format!("{}/{}/s3/aws4_request", date_stamp, region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        cred_scope,
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );

    let k_date = hmac_sha256(format!("AWS4{}", secret_key).as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        access_key, cred_scope, signed_headers, signature
    )
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC key init");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}

pub fn strip_part_placeholder<'a>(s: &'a str, configured_pfx: &str) -> Option<&'a str> {
    if !configured_pfx.is_empty() {
        if let Some(rest) = s.strip_prefix(configured_pfx) {
            return Some(rest);
        }
    }
    if let Some(rest) = s.strip_prefix("__part__:") {
        return Some(rest);
    }
    if let Some(after_dunder) = s.strip_prefix("__") {
        if let Some((slug, rest)) = after_dunder.split_once("_part__:") {
            if !slug.is_empty()
                && slug.len() <= 32
                && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Some(rest);
            }
        }
    }
    None
}

pub fn strip_b64_placeholder<'a>(s: &'a str, configured_pfx: &str) -> Option<&'a str> {
    if !configured_pfx.is_empty() {
        if let Some(rest) = s.strip_prefix(configured_pfx) {
            return Some(rest);
        }
    }
    if let Some(rest) = s.strip_prefix("__b64__:") {
        return Some(rest);
    }
    if let Some(after_dunder) = s.strip_prefix("__") {
        if let Some((slug, rest)) = after_dunder.split_once("_b64__:") {
            if !slug.is_empty()
                && slug.len() <= 32
                && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Some(rest);
            }
        }
    }
    None
}

fn encode_uri_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn encode_s3_key(key: &str) -> String {
    key.split('/')
        .map(encode_uri_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn parse_byte_range(range_hdr: &str, total_len: usize) -> Option<(usize, usize)> {
    if total_len == 0 {
        return None;
    }
    let spec = range_hdr.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: usize = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        Some((start, total_len - 1))
    } else {
        let start: usize = start_s.parse().ok()?;
        if start >= total_len {
            return None;
        }
        let end = if end_s.is_empty() {
            total_len - 1
        } else {
            end_s.parse::<usize>().ok()?.min(total_len - 1)
        };
        if start > end {
            None
        } else {
            Some((start, end))
        }
    }
}

fn sweep_media_tree<'a>(
    dir: &'a std::path::Path,
    ttl: std::time::Duration,
    depth: usize,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<usize>> + Send + 'a>> {
    Box::pin(async move {
        if depth > 4 {
            return Ok(0);
        }
        let Ok(mut rd) = fs::read_dir(dir).await else {
            return Ok(0);
        };
        let now = std::time::SystemTime::now();
        let mut removed = 0usize;
        let mut remaining_entries = 0usize;

        while let Ok(Some(entry)) = rd.next_entry().await {
            let p = entry.path();
            let Ok(meta) = entry.metadata().await else {
                continue;
            };
            if meta.is_dir() {
                removed += sweep_media_tree(&p, ttl, depth + 1).await.unwrap_or(0);
                if p.exists() {
                    remaining_entries += 1;
                }
            } else if meta.is_file() {
                let expired = meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .map(|age| age > ttl)
                    .unwrap_or(false);
                if expired && fs::remove_file(&p).await.is_ok() {
                    removed += 1;
                } else {
                    remaining_entries += 1;
                }
            }
        }
        if depth >= 1 && remaining_entries == 0 {
            let _ = fs::remove_dir(dir).await;
        }
        Ok(removed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_media_key_validation_and_range_parser() {
        assert!(MediaStorage::is_valid_media_key("2026-12-10/0123456789abcdef0123456789abcdef.png"));
        assert!(MediaStorage::is_valid_media_key("bn/2026-12-10/0123456789abcdef0123456789abcdef.webp"));
        assert!(MediaStorage::is_valid_media_key("vid/2026-12-12/0123456789abcdef0123456789abcdef.mp4"));
        assert!(!MediaStorage::is_valid_media_key("../2026-12-10/0123456789abcdef0123456789abcdef.png"));
        assert!(!MediaStorage::is_valid_media_key("2026-12-10/nothex.png"));

        assert_eq!(parse_byte_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(parse_byte_range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(parse_byte_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_byte_range("bytes=100-120", 100), None);
        assert_eq!(
            extract_xml_tag("<InitiateMultipartUploadResult><UploadId>abc-123_xyz</UploadId></InitiateMultipartUploadResult>", "UploadId"),
            Some("abc-123_xyz".to_string())
        );

        assert_eq!(strip_part_placeholder("__aigate_part__:f0", "__aigate_part__:"), Some("f0"));
        assert_eq!(strip_part_placeholder("__tenant_fork_part__:f0", "__aigate_part__:"), Some("f0"));
        assert_eq!(strip_part_placeholder("__part__:f1", "__aigate_part__:"), Some("f1"));
        assert_eq!(strip_part_placeholder("https://example.com/a.jpg", "__aigate_part__:"), None);
        assert_eq!(
            strip_b64_placeholder("__tenant_fork_b64__:image/png:AAAA", "__aigate_b64__:"),
            Some("image/png:AAAA")
        );
        assert_eq!(strip_b64_placeholder("__b64__:AAAA", "__aigate_b64__:"), Some("AAAA"));
    }
}
