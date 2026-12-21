//! Single-user authentication, Argon2id password verification, cookie sessions,
//! loopback local-no-auth mode, login rate limiting, and CSRF middleware.

use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::{
    extract::{ConnectInfo, FromRequestParts, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{COOKIE, HOST, SET_COOKIE, USER_AGENT},
        request::Parts,
    },
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};
use uuid::Uuid;

use crate::{
    AppState,
    config::Settings,
    error::{ApiError, ApiResult},
};

pub const COOKIE_NAME: &str = "rv_session";
pub const LOCAL_NO_AUTH_SESSION: &str = "local-no-auth";
const ROTATION_GRACE_SECS: i64 = 120;
const TOUCH_INTERVAL_SECS: i64 = 60;

#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: i64,
    pub username: String,
    pub password_hash: String,
}

#[derive(Debug, Clone)]
pub struct SessionRow {
    pub id: String,
    pub user_id: i64,
    pub token_hash: String,
    pub prev_token_hash: Option<String>,
    pub device_name: String,
    pub user_agent: String,
    pub ip: String,
    pub remember: bool,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub rotated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: i64,
    pub username: String,
    pub session_id: String,
    pub remember: bool,
    pub local_bypass: bool,
}

#[derive(Clone)]
pub struct LoginLimiter {
    max_failures: usize,
    window_secs: i64,
    inner: Arc<Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>>,
}

impl LoginLimiter {
    pub fn new(max_failures: usize, window_secs: i64) -> Self {
        Self {
            max_failures,
            window_secs,
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn check(&self, key: &str) -> ApiResult<()> {
        let now = Utc::now();
        let cutoff = now - Duration::seconds(self.window_secs);
        let mut map = self.inner.lock().expect("limiter mutex poisoned");
        let queue = map.entry(key.to_string()).or_default();
        while queue.front().is_some_and(|t| *t < cutoff) {
            queue.pop_front();
        }
        if queue.len() >= self.max_failures {
            let oldest = *queue.front().unwrap_or(&now);
            let wait_secs = (oldest + Duration::seconds(self.window_secs) - now)
                .num_seconds()
                .max(1);
            let minutes = ((wait_secs + 59) / 60).max(1);
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "login_rate_limited",
                format!("登录失败次数过多，请 {minutes} 分钟后再试"),
            )
            .with_param("minutes", minutes));
        }
        Ok(())
    }

    pub fn fail(&self, key: &str) {
        let mut map = self.inner.lock().expect("limiter mutex poisoned");
        map.entry(key.to_string())
            .or_default()
            .push_back(Utc::now());
    }

    pub fn success(&self, key: &str) {
        let mut map = self.inner.lock().expect("limiter mutex poisoned");
        map.remove(key);
    }
}

pub fn format_sqlite_dt(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

pub fn parse_sqlite_dt(raw: &str) -> DateTime<Utc> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return dt.with_timezone(&Utc);
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(raw, fmt) {
            return naive.and_utc();
        }
    }
    Utc::now()
}

pub fn hash_password(password: &str) -> ApiResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| ApiError::internal(format!("argon2 hash failed: {e}")))
}

pub fn verify_password(password_hash: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(password_hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    for value in headers.get_all(COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let Some((k, v)) = pair.trim().split_once('=') else {
                continue;
            };
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

pub fn session_cookie_header(settings: &Settings, token: &str, remember: bool) -> HeaderValue {
    let mut parts = vec![
        format!("{COOKIE_NAME}={token}"),
        "Path=/".to_string(),
        "HttpOnly".to_string(),
        "SameSite=Lax".to_string(),
    ];
    if remember {
        parts.push(format!("Max-Age={}", settings.remember_days * 86400));
    }
    if settings.secure_cookies {
        parts.push("Secure".to_string());
    }
    HeaderValue::from_str(&parts.join("; ")).expect("valid cookie header")
}

pub fn clear_cookie_header(settings: &Settings) -> HeaderValue {
    let mut parts = vec![
        format!("{COOKIE_NAME}="),
        "Path=/".to_string(),
        "Max-Age=0".to_string(),
        "HttpOnly".to_string(),
        "SameSite=Lax".to_string(),
    ];
    if settings.secure_cookies {
        parts.push("Secure".to_string());
    }
    HeaderValue::from_str(&parts.join("; ")).expect("valid clear cookie header")
}

pub fn client_ip(peer: Option<IpAddr>, headers: &HeaderMap) -> String {
    if let Some(raw) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = raw.split(',').next()
    {
        let trimmed = first.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    peer.map(|ip| ip.to_string()).unwrap_or_default()
}

fn host_is_loopback(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = if let Some(rest) = raw.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        raw.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1"
    )
}

/// Strict loopback check matching `local_play.py`: peer IP must be loopback, Host must be
/// localhost/127.0.0.1/[::1], and no proxy forwarding headers may be present.
pub fn is_loopback_request(peer: Option<IpAddr>, headers: &HeaderMap) -> bool {
    let Some(ip) = peer else {
        return false;
    };
    if !ip.is_loopback() {
        return false;
    }
    if headers.contains_key("forwarded") || headers.contains_key("x-forwarded-for") {
        return false;
    }
    host_is_loopback(headers)
}

pub fn user_count(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
}

pub fn find_first_user(conn: &Connection) -> rusqlite::Result<Option<UserRow>> {
    conn.query_row(
        "SELECT id, username, password_hash FROM users ORDER BY id ASC LIMIT 1",
        [],
        |r| {
            Ok(UserRow {
                id: r.get(0)?,
                username: r.get(1)?,
                password_hash: r.get(2)?,
            })
        },
    )
    .optional()
}

pub fn find_user_by_name(conn: &Connection, username: &str) -> rusqlite::Result<Option<UserRow>> {
    conn.query_row(
        "SELECT id, username, password_hash FROM users WHERE username = ?1",
        [username],
        |r| {
            Ok(UserRow {
                id: r.get(0)?,
                username: r.get(1)?,
                password_hash: r.get(2)?,
            })
        },
    )
    .optional()
}

pub fn ensure_local_admin(conn: &Connection, settings: &Settings) -> ApiResult<UserRow> {
    if let Some(user) = find_first_user(conn)? {
        return Ok(user);
    }
    let username = settings
        .admin_user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("admin")
        .to_string();
    let password = settings.admin_password.clone().unwrap_or_else(new_token);
    let pw_hash = hash_password(&password)?;
    let now = format_sqlite_dt(Utc::now());
    conn.execute(
        "INSERT INTO users (username, password_hash, created_at, password_changed_at) VALUES (?1, ?2, ?3, ?3)",
        params![username, pw_hash, now],
    )?;
    let id = conn.last_insert_rowid();
    Ok(UserRow {
        id,
        username,
        password_hash: pw_hash,
    })
}

pub fn bootstrap_admin(conn: &Connection, settings: &Settings) -> Result<(), String> {
    if user_count(conn).map_err(|e| e.to_string())? > 0 {
        return Ok(());
    }
    if let (Some(user), Some(pass)) = (&settings.admin_user, &settings.admin_password) {
        let pw_hash = hash_password(pass).map_err(|e| format!("{e:?}"))?;
        let now = format_sqlite_dt(Utc::now());
        conn.execute(
            "INSERT INTO users (username, password_hash, created_at, password_changed_at) VALUES (?1, ?2, ?3, ?3)",
            params![user.trim(), pw_hash, now],
        )
        .map_err(|e| e.to_string())?;
        tracing::info!("created bootstrap admin user {}", user.trim());
    }
    Ok(())
}

pub fn session_lifetime(settings: &Settings, remember: bool) -> Duration {
    if remember {
        Duration::days(settings.remember_days)
    } else {
        Duration::hours(settings.session_idle_hours)
    }
}

pub fn create_session(
    conn: &Connection,
    settings: &Settings,
    user_id: i64,
    ip: &str,
    user_agent: &str,
    remember: bool,
    device_name: &str,
) -> rusqlite::Result<(SessionRow, String)> {
    let token = new_token();
    let token_hash = hash_token(&token);
    let id = Uuid::new_v4().simple().to_string();
    let now = Utc::now();
    let expires_at = now + session_lifetime(settings, remember);
    let device: String = device_name.chars().take(128).collect();
    let ua: String = user_agent.chars().take(512).collect();
    let now_s = format_sqlite_dt(now);
    let exp_s = format_sqlite_dt(expires_at);
    conn.execute(
        "INSERT INTO sessions (id, user_id, token_hash, prev_token_hash, device_name, user_agent, ip, remember, created_at, last_seen_at, expires_at, rotated_at)
         VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?8, ?9, ?8)",
        params![id, user_id, token_hash, device, ua, ip, remember, now_s, exp_s],
    )?;
    Ok((
        SessionRow {
            id,
            user_id,
            token_hash,
            prev_token_hash: None,
            device_name: device,
            user_agent: ua,
            ip: ip.to_string(),
            remember,
            created_at: now,
            last_seen_at: now,
            expires_at,
            rotated_at: now,
        },
        token,
    ))
}

fn row_to_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRow> {
    let created: String = r.get(8)?;
    let seen: String = r.get(9)?;
    let expires: String = r.get(10)?;
    let rotated: String = r.get(11)?;
    Ok(SessionRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        token_hash: r.get(2)?,
        prev_token_hash: r.get(3)?,
        device_name: r.get(4)?,
        user_agent: r.get(5)?,
        ip: r.get(6)?,
        remember: r.get(7)?,
        created_at: parse_sqlite_dt(&created),
        last_seen_at: parse_sqlite_dt(&seen),
        expires_at: parse_sqlite_dt(&expires),
        rotated_at: parse_sqlite_dt(&rotated),
    })
}

pub fn lookup_session(
    conn: &Connection,
    token: Option<&str>,
) -> rusqlite::Result<Option<SessionRow>> {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    let h = hash_token(token);
    let sess = conn
        .query_row(
            "SELECT id, user_id, token_hash, prev_token_hash, device_name, user_agent, ip, remember, created_at, last_seen_at, expires_at, rotated_at
             FROM sessions WHERE token_hash = ?1 OR prev_token_hash = ?1 LIMIT 1",
            [&h],
            row_to_session,
        )
        .optional()?;
    let Some(sess) = sess else {
        return Ok(None);
    };
    let now = Utc::now();
    if sess.expires_at <= now {
        conn.execute("DELETE FROM sessions WHERE id = ?1", [&sess.id])?;
        return Ok(None);
    }
    if sess.token_hash != h && (now - sess.rotated_at).num_seconds() > ROTATION_GRACE_SECS {
        return Ok(None);
    }
    Ok(Some(sess))
}

pub fn touch_session(
    conn: &Connection,
    settings: &Settings,
    sess: &SessionRow,
    ip: &str,
) -> rusqlite::Result<()> {
    let now = Utc::now();
    if (now - sess.last_seen_at).num_seconds() < TOUCH_INTERVAL_SECS {
        return Ok(());
    }
    let expires = now + session_lifetime(settings, sess.remember);
    conn.execute(
        "UPDATE sessions SET last_seen_at = ?1, ip = ?2, expires_at = ?3 WHERE id = ?4",
        params![
            format_sqlite_dt(now),
            ip,
            format_sqlite_dt(expires),
            sess.id
        ],
    )?;
    Ok(())
}

pub fn maybe_rotate(
    conn: &Connection,
    settings: &Settings,
    sess: &SessionRow,
) -> rusqlite::Result<Option<HeaderValue>> {
    if !sess.remember {
        return Ok(None);
    }
    let now = Utc::now();
    if now - sess.rotated_at < Duration::days(settings.token_rotate_days) {
        return Ok(None);
    }
    let token = new_token();
    let new_hash = hash_token(&token);
    conn.execute(
        "UPDATE sessions SET prev_token_hash = token_hash, token_hash = ?1, rotated_at = ?2 WHERE id = ?3",
        params![new_hash, format_sqlite_dt(now), sess.id],
    )?;
    Ok(Some(session_cookie_header(settings, &token, true)))
}

pub fn peer_ip_from_parts(parts: &Parts) -> Option<IpAddr> {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip())
}

#[derive(Debug, Clone, Copy)]
pub struct PeerIp(pub Option<IpAddr>);

impl<S: Send + Sync> FromRequestParts<S> for PeerIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(peer_ip_from_parts(parts)))
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = peer_ip_from_parts(parts);
        let settings = state
            .settings
            .read()
            .expect("settings lock poisoned")
            .clone();
        let token = extract_cookie(&parts.headers, COOKIE_NAME);
        let ip = client_ip(peer, &parts.headers);
        let allow_local_bypass =
            settings.local_no_auth && is_loopback_request(peer, &parts.headers);

        // Waiting for the SQLite writer must not occupy a Tokio worker.
        let db = state.db.clone();
        tokio::task::spawn_blocking(move || {
            db.write(|conn| {
                if let Some(sess) = lookup_session(conn, token.as_deref())? {
                    let user: Option<UserRow> = conn
                        .query_row(
                            "SELECT id, username, password_hash FROM users WHERE id = ?1",
                            [sess.user_id],
                            |r| {
                                Ok(UserRow {
                                    id: r.get(0)?,
                                    username: r.get(1)?,
                                    password_hash: r.get(2)?,
                                })
                            },
                        )
                        .optional()?;
                    if let Some(user) = user {
                        let _ = touch_session(conn, &settings, &sess, &ip);
                        return Ok(Ok(AuthUser {
                            user_id: user.id,
                            username: user.username,
                            session_id: sess.id,
                            remember: sess.remember,
                            local_bypass: false,
                        }));
                    }
                }

                if allow_local_bypass {
                    match ensure_local_admin(conn, &settings) {
                        Ok(user) => {
                            return Ok(Ok(AuthUser {
                                user_id: user.id,
                                username: user.username,
                                session_id: LOCAL_NO_AUTH_SESSION.to_string(),
                                remember: true,
                                local_bypass: true,
                            }));
                        }
                        Err(err) => return Ok(Err(err)),
                    }
                }

                Ok(Err(ApiError::unauthorized(
                    "请先登录",
                    "authentication_required",
                )))
            })
        })
        .await
        .map_err(ApiError::internal)??
    }
}

pub async fn csrf_middleware(
    State(_state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method();
    let is_safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if !is_safe
        && request.uri().path().starts_with("/api/")
        && !request.headers().contains_key("x-requested-with")
    {
        return ApiError::forbidden("缺少 X-Requested-With 请求头", "csrf_header_missing")
            .into_response();
    }
    next.run(request).await
}

pub fn user_agent_header(headers: &HeaderMap) -> String {
    headers
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

pub fn append_set_cookie(headers: &mut HeaderMap, cookie: HeaderValue) {
    headers.append(SET_COOKIE, cookie);
}
