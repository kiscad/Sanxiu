//! Match rclone and Google error codes against a closed set of safe messages.
use super::transport::Diagnostics;

pub(super) const MISSING_RCLONE: &str =
    "Install rclone in PATH or ~/.local/bin · 请安装 rclone 并放入 PATH 或 ~/.local/bin";
pub(super) const RCLONE_PERMISSIONS: &str = "Cannot execute rclone · 请检查 rclone 的执行权限";
pub(super) const START_RCLONE: &str = "Cannot start rclone · 无法启动 rclone";
pub(super) const NO_CLIENT: &str = "No desktop OAuth client. Add client_secret.json and retry · 未找到桌面 OAuth 客户端文件，请放入 client_secret.json 后重试";
pub(super) const CLIENT_FILE: &str = "Invalid or unreadable client_secret.json · 无法读取有效的 client_secret.json，请重新下载桌面 OAuth 客户端文件";
pub(super) const DESKTOP_CLIENT: &str = "Use a Desktop app OAuth client · 请选择桌面应用类型的 OAuth 客户端，重新下载 client_secret.json";
pub(super) const CLIENT_REJECTED: &str =
    "Google rejected the OAuth client · Google 未接受客户端，请检查桌面 OAuth 凭据和回调配置";
pub(super) const MISSING_TOKEN: &str =
    "No valid Drive refresh token. Authorize again · 未取得有效的 Drive 刷新令牌，请重新授权";
pub(super) const BROWSER: &str =
    "Browser did not start. Check your default browser · 无法打开授权页，请检查系统默认浏览器";
pub(super) const AUTH_TIMEOUT: &str = "Drive sign-in timed out. Retry in the browser · 等待 Google 授权超时，请重新连接并在浏览器中完成授权";
pub(super) const REQUEST_TIMEOUT: &str =
    "Drive request timed out · Google Drive 请求超时，请检查网络";
pub(super) const AUTH_ERROR: &str = "Drive authorization failed. Check browser and OAuth setup · 授权失败，请检查浏览器提示和 OAuth 配置";
pub(super) const TRANSFER_ERROR: &str = "Drive request failed. Check network, storage and authorization · Google Drive 请求失败，请检查网络、空间和授权";
pub(super) const HASH_UNSUPPORTED: &str =
    "Drive hash unavailable · 当前 rclone 无法读取 Drive 校验值";

const CALLBACK: &str = "Cannot start OAuth callback. Check local port 53682 · 本机授权回调启动失败，请检查 53682 端口占用和监听权限";
const DENIED: &str = "Drive access denied. Check consent and test users · 授权被拒绝，请检查是否同意授权、账号是否在测试用户中";
const REAUTHORIZE: &str = "Drive authorization expired or revoked. Reconnect · Google 授权已失效，请重新连接 Google Drive";
const API_DISABLED: &str =
    "Enable the Google Drive API for this OAuth project · 请在 OAuth 项目中启用 Google Drive API";
const PERMISSION: &str = "Drive permission denied. Verify account and client · Drive 权限不足，请检查 Google 账号与 OAuth 客户端";
const QUOTA: &str = "Drive storage full · Google Drive 存储空间不足";
const RATE_LIMITED: &str = "Drive rate limit. Retry later · Google Drive 请求过于频繁，请稍后重试";
const NETWORK: &str =
    "Cannot reach Google. Check your network or proxy · 无法连接 Google，请检查网络或代理";
const OUTDATED: &str =
    "Unsupported rclone options. Update rclone · 当前 rclone 不支持所需选项，请更新 rclone";
const AUTH_CANCELLED: &str = "Drive authorization cancelled · 已取消 Google Drive 授权";
const SERVER: &str = "Drive temporarily unavailable · Google Drive 服务暂时不可用，请稍后重试";

pub(crate) fn retryable(message: &str) -> bool {
    matches!(message, NETWORK | REQUEST_TIMEOUT | RATE_LIMITED | SERVER)
}

pub(super) fn classify(log: &Diagnostics, auth: bool) -> &'static str {
    let has = |items: &[&str]| items.iter().any(|s| log.contains(s));
    if !auth
        && has(&[
            "unknown flag: --hash-type",
            "unknown hash type \"sha-256\"",
            "hash type not supported",
            "unsupported hash type",
        ])
    {
        return HASH_UNSUPPORTED;
    }
    if has(&[
        "unknown flag:",
        "unknown command ",
        "flag provided but not defined",
    ]) {
        return OUTDATED;
    }
    if auth {
        if has(&[
            "failed to start auth webserver",
            "address already in use",
            "listen tcp 127.0.0.1:53682",
        ]) {
            return CALLBACK;
        }
        if has(&["failed to open browser automatically", "no browser found"]) {
            return BROWSER;
        }
        if has(&[
            "oauth authentication was cancelled",
            "authorization cancelled",
            "authorization canceled",
        ]) {
            return AUTH_CANCELLED;
        }
        if has(&[
            "access_denied",
            "access denied",
            "admin_policy_enforced",
            "org_internal",
            "user denied",
        ]) {
            return DENIED;
        }
    }
    // The same OAuth errors may be reported while refreshing a token during
    // an ordinary listing. Google also uses HTTP 403 for API and quota errors.
    if has(&[
        "invalid_client",
        "deleted_client",
        "unauthorized_client",
        "redirect_uri_mismatch",
        "invalid_scope",
        "invalid client secret",
    ]) {
        CLIENT_REJECTED
    } else if has(&[
        "invalid_grant",
        "token has been expired or revoked",
        "no refresh token",
        "rclone config reconnect",
    ]) {
        REAUTHORIZE
    } else if has(&[
        "accessnotconfigured",
        "service_disabled",
        "drive api has not been used",
        "drive api is disabled",
    ]) {
        API_DISABLED
    } else if has(&["storagequotaexceeded", "storage quota has been exceeded"]) {
        QUOTA
    } else if has(&[
        "ratelimitexceeded",
        "rate_limit_exceeded",
        "userratelimitexceeded",
        "error 429",
        "too many requests",
    ]) {
        RATE_LIMITED
    } else if has(&[
        "error 500",
        "error 502",
        "error 503",
        "error 504",
        "backenderror",
        "service unavailable",
        "502 bad gateway",
    ]) {
        SERVER
    } else if has(&[
        "insufficientpermissions",
        "insufficient authentication scopes",
        "insufficientfilepermissions",
        "error 403",
        "permission_denied",
    ]) {
        PERMISSION
    } else if has(&[
        "i/o timeout",
        "context deadline exceeded",
        "tls handshake timeout",
        "connection timed out",
    ]) {
        REQUEST_TIMEOUT
    } else if has(&[
        "no such host",
        "dial tcp",
        "connection refused",
        "network is unreachable",
        "connection reset",
        "proxyconnect tcp",
        "temporary failure in name resolution",
    ]) {
        NETWORK
    } else if auth {
        AUTH_ERROR
    } else {
        TRANSFER_ERROR
    }
}
