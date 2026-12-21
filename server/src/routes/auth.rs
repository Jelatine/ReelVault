use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, patch, post},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppState,
    auth::{
        self, AuthUser, COOKIE_NAME, PeerIp, append_set_cookie, clear_cookie_header, client_ip,
        create_session, ensure_local_admin, extract_cookie, find_user_by_name, format_sqlite_dt,
        hash_password, is_loopback_request, lookup_session, maybe_rotate, parse_sqlite_dt,
        session_cookie_header, user_agent_header, user_count, verify_password,
    },
    error::{ApiError, ApiResult},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/setup", post(setup))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/me", get(me))
        .route("/api/auth/password", post(change_password))
        .route("/api/auth/sessions", get(list_sessions))
        .route("/api/auth/sessions/revoke-others", post(revoke_others))
        .route(
            "/api/auth/sessions/{session_id}",
            patch(rename_session).delete(delete_session),
        )
}

#[derive(Deserialize)]
struct SetupBody {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
    #[serde(default)]
    remember: bool,
    #[serde(default)]
    device_name: String,
}

#[derive(Deserialize)]
struct PasswordBody {
    current_password: String,
    new_password: String,
    #[serde(default = "default_true")]
    logout_others: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct RenameBody {
    device_name: String,
}

#[derive(Serialize)]
struct SessionResponse {
    id: String,
    device_name: String,
    user_agent: String,
    ip: String,
    remember: bool,
    created_at: String,
    last_seen_at: String,
    expires_at: String,
    current: bool,
}

async fn auth_status(
    State(state): State<AppState>,
    PeerIp(peer): PeerIp,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let settings = state.settings.read().expect("settings lock").clone();
    let local_bypass = settings.local_no_auth && is_loopback_request(peer, &headers);
    let token = extract_cookie(&headers, COOKIE_NAME);

    let (setup_required, authenticated) = state.db.write(|conn| {
        if local_bypass {
            let _ = ensure_local_admin(conn, &settings);
            return Ok((false, true));
        }
        let count = user_count(conn)?;
        let sess = lookup_session(conn, token.as_deref())?;
        Ok((count == 0, sess.is_some()))
    })?;

    Ok(Json(json!({
        "setup_required": setup_required,
        "authenticated": authenticated,
        "local_no_auth": local_bypass,
    })))
}

async fn setup(
    State(state): State<AppState>,
    PeerIp(peer): PeerIp,
    headers: HeaderMap,
    Json(body): Json<SetupBody>,
) -> ApiResult<impl IntoResponse> {
    let username = body.username.trim().to_string();
    if username.is_empty()
        || username.len() > 64
        || body.password.len() < 6
        || body.password.len() > 256
    {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "用户名需为 1–64 字符，密码至少 6 位",
        ));
    }
    let settings = state.settings.read().expect("settings lock").clone();
    let ip = client_ip(peer, &headers);
    let ua = user_agent_header(&headers);
    let pw_hash = hash_password(&body.password)?;

    let token = state.db.write(|conn| -> rusqlite::Result<ApiResult<String>> {
        if user_count(conn)? > 0 {
            return Ok(Err(ApiError::conflict("管理员账号已存在", "admin_exists")));
        }
        let now = format_sqlite_dt(Utc::now());
        conn.execute(
            "INSERT INTO users (username, password_hash, created_at, password_changed_at) VALUES (?1, ?2, ?3, ?3)",
            params![username, pw_hash, now],
        )?;
        let user_id = conn.last_insert_rowid();
        let (_, token) = create_session(conn, &settings, user_id, &ip, &ua, true, "初始化设备")?;
        Ok(Ok(token))
    })??;

    let mut resp_headers = HeaderMap::new();
    append_set_cookie(
        &mut resp_headers,
        session_cookie_header(&settings, &token, true),
    );
    Ok((resp_headers, Json(json!({ "username": username }))))
}

async fn login(
    State(state): State<AppState>,
    PeerIp(peer): PeerIp,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> ApiResult<impl IntoResponse> {
    let settings = state.settings.read().expect("settings lock").clone();
    let ip = client_ip(peer, &headers);
    state.login_limiter.check(&ip)?;

    let username = body.username.trim().to_string();
    let user = state.db.read(|conn| find_user_by_name(conn, &username))?;
    let Some(user) = user else {
        state.login_limiter.fail(&ip);
        return Err(ApiError::unauthorized(
            "用户名或密码错误",
            "invalid_credentials",
        ));
    };
    if !verify_password(&user.password_hash, &body.password) {
        state.login_limiter.fail(&ip);
        return Err(ApiError::unauthorized(
            "用户名或密码错误",
            "invalid_credentials",
        ));
    }

    state.login_limiter.success(&ip);
    let device = {
        let trimmed = body.device_name.trim();
        if trimmed.is_empty() {
            "未命名设备"
        } else {
            trimmed
        }
    };
    let ua = user_agent_header(&headers);
    let (sess, token) = state
        .db
        .write(|conn| create_session(conn, &settings, user.id, &ip, &ua, body.remember, device))?;

    let mut resp_headers = HeaderMap::new();
    append_set_cookie(
        &mut resp_headers,
        session_cookie_header(&settings, &token, body.remember),
    );
    Ok((
        resp_headers,
        Json(json!({
            "username": user.username,
            "session_id": sess.id,
            "remember": sess.remember,
        })),
    ))
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<impl IntoResponse> {
    let settings = state.settings.read().expect("settings lock").clone();
    let token = extract_cookie(&headers, COOKIE_NAME);
    state.db.write(|conn| {
        if let Some(sess) = lookup_session(conn, token.as_deref())? {
            conn.execute("DELETE FROM sessions WHERE id = ?1", [&sess.id])?;
        }
        Ok(())
    })?;
    let mut resp_headers = HeaderMap::new();
    append_set_cookie(&mut resp_headers, clear_cookie_header(&settings));
    Ok((resp_headers, Json(json!({ "ok": true }))))
}

async fn me(State(state): State<AppState>, auth: AuthUser) -> ApiResult<impl IntoResponse> {
    let settings = state.settings.read().expect("settings lock").clone();
    let mut resp_headers = HeaderMap::new();
    if !auth.local_bypass {
        let rotated = state.db.write(|conn| -> rusqlite::Result<Option<_>> {
            let sess = conn
                .query_row(
                    "SELECT id, user_id, token_hash, prev_token_hash, device_name, user_agent, ip, remember, created_at, last_seen_at, expires_at, rotated_at
                     FROM sessions WHERE id = ?1",
                    [&auth.session_id],
                    |r| {
                        let c: String = r.get(8)?;
                        let s: String = r.get(9)?;
                        let e: String = r.get(10)?;
                        let rot: String = r.get(11)?;
                        Ok(auth::SessionRow {
                            id: r.get(0)?,
                            user_id: r.get(1)?,
                            token_hash: r.get(2)?,
                            prev_token_hash: r.get(3)?,
                            device_name: r.get(4)?,
                            user_agent: r.get(5)?,
                            ip: r.get(6)?,
                            remember: r.get(7)?,
                            created_at: parse_sqlite_dt(&c),
                            last_seen_at: parse_sqlite_dt(&s),
                            expires_at: parse_sqlite_dt(&e),
                            rotated_at: parse_sqlite_dt(&rot),
                        })
                    },
                )
                .optional()?;
            if let Some(sess) = sess {
                maybe_rotate(conn, &settings, &sess)
            } else {
                Ok(None)
            }
        })?;
        if let Some(cookie) = rotated {
            append_set_cookie(&mut resp_headers, cookie);
        }
    }
    Ok((
        resp_headers,
        Json(json!({
            "username": auth.username,
            "session_id": auth.session_id,
            "remember": auth.remember,
            "local_no_auth": auth.local_bypass,
        })),
    ))
}

async fn change_password(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<PasswordBody>,
) -> ApiResult<Json<Value>> {
    if body.new_password.len() < 6 || body.new_password.len() > 256 {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "新密码至少 6 位",
        ));
    }
    let user = state.db.read(|conn| {
        conn.query_row(
            "SELECT id, username, password_hash FROM users WHERE id = ?1",
            [auth.user_id],
            |r| {
                Ok(auth::UserRow {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    password_hash: r.get(2)?,
                })
            },
        )
    })?;
    if !verify_password(&user.password_hash, &body.current_password) {
        return Err(ApiError::bad_request(
            "当前密码不正确",
            "current_password_incorrect",
        ));
    }
    let new_hash = hash_password(&body.new_password)?;
    let now = format_sqlite_dt(Utc::now());
    let revoked = state.db.write(|conn| {
        conn.execute(
            "UPDATE users SET password_hash = ?1, password_changed_at = ?2 WHERE id = ?3",
            params![new_hash, now, auth.user_id],
        )?;
        if body.logout_others {
            conn.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND id != ?2",
                params![auth.user_id, auth.session_id],
            )
        } else {
            Ok(0)
        }
    })?;
    Ok(Json(json!({ "ok": true, "revoked": revoked })))
}

async fn list_sessions(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<SessionResponse>>> {
    let now = format_sqlite_dt(Utc::now());
    let items = state.db.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, device_name, user_agent, ip, remember, created_at, last_seen_at, expires_at
             FROM sessions WHERE user_id = ?1 AND expires_at > ?2 ORDER BY last_seen_at DESC",
        )?;
        let rows = stmt.query_map(params![auth.user_id, now], |r| {
            let id: String = r.get(0)?;
            let created: String = r.get(5)?;
            let seen: String = r.get(6)?;
            let expires: String = r.get(7)?;
            Ok(SessionResponse {
                current: id == auth.session_id,
                id,
                device_name: r.get(1)?,
                user_agent: r.get(2)?,
                ip: r.get(3)?,
                remember: r.get(4)?,
                created_at: parse_sqlite_dt(&created).to_rfc3339(),
                last_seen_at: parse_sqlite_dt(&seen).to_rfc3339(),
                expires_at: parse_sqlite_dt(&expires).to_rfc3339(),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    })?;
    Ok(Json(items))
}

async fn rename_session(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(session_id): Path<String>,
    Json(body): Json<RenameBody>,
) -> ApiResult<Json<Value>> {
    let name: String = body.device_name.trim().chars().take(128).collect();
    if name.is_empty() {
        return Err(ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_error",
            "设备名称不能为空",
        ));
    }
    let updated = state.db.write(|conn| {
        conn.execute(
            "UPDATE sessions SET device_name = ?1 WHERE id = ?2 AND user_id = ?3",
            params![name, session_id, auth.user_id],
        )
    })?;
    if updated == 0 {
        return Err(ApiError::not_found("会话不存在", "session_not_found"));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn delete_session(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(session_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let deleted = state.db.write(|conn| {
        conn.execute(
            "DELETE FROM sessions WHERE id = ?1 AND user_id = ?2",
            params![session_id, auth.user_id],
        )
    })?;
    if deleted == 0 {
        return Err(ApiError::not_found("会话不存在", "session_not_found"));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn revoke_others(State(state): State<AppState>, auth: AuthUser) -> ApiResult<Json<Value>> {
    let revoked = state.db.write(|conn| {
        conn.execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND id != ?2",
            params![auth.user_id, auth.session_id],
        )
    })?;
    Ok(Json(json!({ "revoked": revoked })))
}
