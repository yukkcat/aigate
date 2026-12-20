//! Unified structured classifier distinguishing local downstream client/user rejections
//! from genuine upstream channel operational faults across New-API logs, New-API async tasks,
//! and Sub2API error telemetry.

use crate::config::{detect_upstream_ops_fault, UpstreamOpsFault};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteLogOrigin {
    NewApiLog,
    NewApiTask,
    Sub2ApiError,
}

#[derive(Debug, Clone)]
pub struct SiteErrorContext<'a> {
    pub origin: SiteLogOrigin,
    pub status: u16,
    pub channel_id: i64,
    pub content: &'a str,
    pub other_json: Option<&'a Value>,
    pub sub2api_owner: &'a str,
    pub sub2api_phase: &'a str,
}

#[derive(Debug, Clone)]
pub struct SiteErrorClassification {
    /// True when the error originated from local downstream user/token/client rejection
    /// (quota pre-consume failure, disabled/expired user key, client rate limit, invalid params).
    pub is_local_rejection: bool,
    /// Normalized HTTP status recorded into reliability counters.
    /// Folds local 429/5xx rejections into 400 so client-side rejections never tank validSuccessPct.
    pub counter_status: u16,
    /// Genuine upstream operational fault (quota/auth/channel unavailability) when NOT a local
    /// rejection and channel/dispatch conditions are satisfied.
    pub upstream_fault: Option<UpstreamOpsFault>,
}

/// Inspects New-API `admin_info.request_policy` (when present and non-empty) to determine
/// whether the request actually reached an upstream provider or failed purely during local
/// routing/pre-consume before any upstream call.
fn inspect_request_policy_upstream_dispatch(other_json: Option<&Value>) -> Option<bool> {
    let arr = other_json?
        .pointer("/admin_info/request_policy")
        .and_then(|v| v.as_array())?;
    if arr.is_empty() {
        return None;
    }
    let reached_upstream = arr.iter().any(|step| {
        let err_src = step
            .get("error_source")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let dec_src = step
            .pointer("/decision/source")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let dec_reason = step
            .pointer("/decision/reason")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        err_src.eq_ignore_ascii_case("upstream")
            || dec_src.eq_ignore_ascii_case("upstream")
            || dec_reason.eq_ignore_ascii_case("upstream_failure")
    });
    Some(reached_upstream)
}

/// Returns true when a New-API / Sub2API log entry represents a local downstream client/user
/// rejection rather than an upstream channel error.
pub fn is_newapi_local_client_or_quota_rejection(
    status: u16,
    content: &str,
    other_json: Option<&Value>,
) -> bool {
    let mut err_type = "";
    let mut err_code = "";
    let mut has_task_plugin = false;
    if let Some(op) = other_json {
        err_type = op.get("error_type").and_then(|v| v.as_str()).unwrap_or("").trim();
        err_code = op.get("error_code").and_then(|v| v.as_str()).unwrap_or("").trim();
        has_task_plugin = op.pointer("/admin_info/task_plugin").is_some()
            || op.pointer("/root_info/task_plugin").is_some();

        // 1. Explicit New-API local error type: only `channel:*` and explicit upstream
        //    transport/response error codes represent real upstream failures.
        if err_type.eq_ignore_ascii_case("new_api_error") {
            let ec_low = err_code.to_ascii_lowercase();
            let is_upstream_newapi_code = ec_low.starts_with("channel:")
                || matches!(
                    ec_low.as_str(),
                    "bad_response_status_code"
                        | "bad_response"
                        | "bad_response_body"
                        | "empty_response"
                        | "do_request_failed"
                        | "read_response_body_failed"
                        | "aws_invoke_error"
                );
            if !ec_low.is_empty() && !is_upstream_newapi_code {
                return true;
            }
        }

        // 2. When `request_policy` is explicitly populated yet recorded zero upstream dispatch
        //    attempts/failures (and the error is not a routing "no available channel" 503),
        //    the request failed purely on the local site before hitting any upstream.
        if !has_task_plugin && matches!(status, 401 | 402 | 403 | 429) {
            if let Some(false) = inspect_request_policy_upstream_dispatch(Some(op)) {
                return true;
            }
        }
    }

    let low = content.to_lowercase();
    let has_upstream_json_body = content.contains('{') || low.contains("\"error\"");
    let has_upstream_req_id = low.contains("request id:") || low.contains("request_id");

    // 3. Plain-text local downstream user/token billing & auth phrases (covers 401/402/403/429
    //    and both ASCII `$` and fullwidth `＄` currency formatting).
    let is_plain_local_quota_phrase = matches!(status, 401 | 402 | 403 | 429)
        && !has_upstream_json_body
        && (low.contains("not enough quota to pre-consume")
            || (low.contains("pre-consume") && low.contains("remaining") && low.contains("required"))
            || low.contains("insufficient user quota")
            || low.contains("user quota is not enough")
            || low.contains("subscription quota is insufficient")
            || low.contains("token quota is not enough")
            || low.contains("token is expired")
            || low.contains("token is disabled")
            || low.contains("token has been disabled")
            || content.contains("预扣费额度")
            || content.contains("預扣費額度")
            || content.contains("用户额度不足")
            || content.contains("用户余额不足")
            || content.contains("使用者額度不足")
            || content.contains("订阅额度不足")
            || content.contains("令牌额度已用尽")
            || content.contains("该令牌状态不可用")
            || content.contains("该令牌已过期"));

    if is_plain_local_quota_phrase {
        // 3a. New-API async task-plugin routes (e.g. `/v1/images/tasks`) wrap local downstream
        //     pre-consume / insufficient-user-quota rejections under `error_type=openai_error`,
        //     `error_code=bad_response_status_code`, with plain-text message and no upstream JSON.
        if has_task_plugin {
            return true;
        }
        // 3b. Local plain-text currency-formatted quota rejections (fullwidth `＄` or
        //     `bad_response_status_code` without an upstream JSON body or upstream request id).
        if !has_upstream_req_id
            && (content.contains('＄') || err_code.eq_ignore_ascii_case("bad_response_status_code"))
        {
            return true;
        }
        // 3c. Fallback when `other` metadata is absent or explicitly `new_api_error`.
        //     Preserve genuine commercial upstream vendor quota errors (`error_type=openai_error`
        //     with `error_code=insufficient_user_quota` or explicit upstream JSON / request id).
        let explicitly_upstream_vendor = !err_type.is_empty()
            && !err_type.eq_ignore_ascii_case("new_api_error");
        if !explicitly_upstream_vendor {
            return true;
        }
    }

    false
}

/// Unified entry point for New-API standard logs, New-API async tasks, and Sub2API errors.
pub fn classify_site_error(ctx: &SiteErrorContext<'_>) -> SiteErrorClassification {
    let sub2api_client = ctx.origin == SiteLogOrigin::Sub2ApiError
        && (ctx.sub2api_owner.eq_ignore_ascii_case("client")
            || matches!(
                ctx.sub2api_phase.trim().to_ascii_lowercase().as_str(),
                "request" | "auth"
            ));

    let is_local_rejection = sub2api_client
        || is_newapi_local_client_or_quota_rejection(ctx.status, ctx.content, ctx.other_json);

    let counter_status = if is_local_rejection && (ctx.status == 429 || ctx.status >= 500 || ctx.status == 0) {
        400u16
    } else {
        ctx.status
    };

    let upstream_fault = if !is_local_rejection && ctx.channel_id > 0 {
        detect_upstream_ops_fault(ctx.status, ctx.content)
            .filter(|f| !(ctx.status == 400 && f.code == "upstream_quota_exhausted"))
    } else {
        None
    };

    SiteErrorClassification {
        is_local_rejection,
        counter_status,
        upstream_fault,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_policy_without_upstream_dispatch_is_classified_as_local() {
        let other = json!({
            "admin_info": {
                "request_policy": [
                    { "attempt": 1, "channel_id": 12, "decision": { "action": "attempt", "reason": "channel_selected", "source": "routing" } }
                ]
            },
            "error_type": "openai_error",
            "error_code": "insufficient_user_quota",
            "status_code": 403
        });
        let res = classify_site_error(&SiteErrorContext {
            origin: SiteLogOrigin::NewApiLog,
            status: 403,
            channel_id: 12,
            content: "status_code=403, Not enough quota to pre-consume for this request: $0.001 remaining, $0.05 required",
            other_json: Some(&other),
            sub2api_owner: "",
            sub2api_phase: "",
        });
        assert!(res.is_local_rejection);
        assert!(res.upstream_fault.is_none());
    }

    #[test]
    fn request_policy_with_upstream_dispatch_preserves_real_upstream_quota_alert() {
        let other = json!({
            "admin_info": {
                "request_policy": [
                    { "attempt": 1, "channel_id": 12, "decision": { "action": "attempt", "reason": "channel_selected", "source": "routing" } },
                    { "attempt": 1, "channel_id": 12, "status": 403, "error_source": "upstream", "decision": { "action": "failure", "reason": "upstream_failure", "source": "upstream" } }
                ]
            },
            "error_type": "openai_error",
            "error_code": "insufficient_user_quota",
            "status_code": 403
        });
        let res = classify_site_error(&SiteErrorContext {
            origin: SiteLogOrigin::NewApiLog,
            status: 403,
            channel_id: 12,
            content: "status_code=403, {\"error\":{\"message\":\"Not enough quota\",\"type\":\"new_api_error\"}}",
            other_json: Some(&other),
            sub2api_owner: "",
            sub2api_phase: "",
        });
        assert!(!res.is_local_rejection);
        assert_eq!(res.upstream_fault.expect("upstream quota alert").code, "upstream_quota_exhausted");
    }

    #[test]
    fn local_client_429_and_402_fold_into_400_and_never_trigger_upstream_fault() {
        let other = json!({
            "error_type": "new_api_error",
            "error_code": "rate_limit_exceeded",
            "status_code": 429
        });
        let res = classify_site_error(&SiteErrorContext {
            origin: SiteLogOrigin::NewApiLog,
            status: 429,
            channel_id: 7,
            content: "status_code=429, user rate limit exceeded",
            other_json: Some(&other),
            sub2api_owner: "",
            sub2api_phase: "",
        });
        assert!(res.is_local_rejection);
        assert_eq!(res.counter_status, 400);
        assert!(res.upstream_fault.is_none());

        let task_res = classify_site_error(&SiteErrorContext {
            origin: SiteLogOrigin::NewApiTask,
            status: 402,
            channel_id: 46,
            content: "status_code=402, 用户余额不足，请先充值",
            other_json: None,
            sub2api_owner: "",
            sub2api_phase: "",
        });
        assert!(task_res.is_local_rejection);
        assert!(task_res.upstream_fault.is_none());
    }
}
