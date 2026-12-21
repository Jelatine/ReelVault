use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use rusqlite::{OptionalExtension, params_from_iter};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::{
    AppState,
    auth::AuthUser,
    error::ApiResult,
    library::{VIDEO_SELECT_COLS, VideoRow, metadata_values},
    search_syntax::{auto_group_sql, parse_auto_group},
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/auto-groups", get(list_groups))
        .route("/api/auto-groups/{key}", get(group_detail))
}

fn group_json(key: &str, count: i64, sample: Option<&VideoRow>) -> ApiResult<Value> {
    let (kind, value) = parse_auto_group(key)?;
    let mut obj = json!({
        "key": key,
        "kind": kind,
        "value": value,
        "count": count,
    });
    if kind == "device" {
        let (make, model) = match sample {
            Some(v) => {
                let m = metadata_values(&v.meta, &v.metadata_overrides, &v.custom_fields);
                (
                    m.get("device_make").cloned().unwrap_or(Value::Null),
                    m.get("device_model").cloned().unwrap_or(Value::Null),
                )
            }
            None => (Value::Null, Value::Null),
        };
        if let Some(map) = obj.as_object_mut() {
            map.insert("device_make".to_string(), make);
            map.insert("device_model".to_string(), model);
        }
    }
    Ok(obj)
}

async fn list_groups(State(state): State<AppState>, _auth: AuthUser) -> ApiResult<Json<Value>> {
    let res = state.db.read(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let mut year_map: BTreeMap<String, (i64, Vec<Value>)> = BTreeMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT strftime('%Y-%m', captured_at) AS ym, COUNT(*)
                 FROM videos
                 WHERE deleted_at IS NULL AND status = 'ready' AND captured_at IS NOT NULL
                 GROUP BY ym ORDER BY ym DESC",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (ym, cnt) = row?;
                if ym.len() >= 7 {
                    let year = ym[..4].to_string();
                    let entry = year_map.entry(year).or_insert_with(|| (0, Vec::new()));
                    entry.0 += cnt;
                    if let Ok(m_obj) = group_json(&format!("month:{ym}"), cnt, None) {
                        entry.1.push(m_obj);
                    }
                }
            }
        }
        let years: Vec<Value> = year_map
            .into_iter()
            .rev()
            .filter_map(|(y, (cnt, months))| {
                group_json(&format!("year:{y}"), cnt, None)
                    .ok()
                    .map(|g| json!({ "group": g, "months": months }))
            })
            .collect();

        let mut devices: Vec<Value> = Vec::new();
        {
            let sql = format!(
                "SELECT grp.device, grp.cnt, {VIDEO_SELECT_COLS}
                 FROM (
                     SELECT reelvault_device(meta, metadata_overrides) AS device,
                            COUNT(*) AS cnt, MIN(id) AS sample_id
                     FROM videos WHERE deleted_at IS NULL AND status = 'ready'
                     GROUP BY device
                 ) grp
                 JOIN videos ON videos.id = grp.sample_id"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |r| {
                let dev: String = r.get(0)?;
                let cnt: i64 = r.get(1)?;
                let meta_raw: Option<String> = r.get(28)?;
                let overrides_raw: Option<String> = r.get(29)?;
                let custom_raw: Option<String> = r.get(30)?;
                Ok((dev, cnt, meta_raw, overrides_raw, custom_raw))
            })?;
            for row in rows {
                let (dev, cnt, meta_raw, overrides_raw, custom_raw) = row?;
                let meta = meta_raw
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let overrides = overrides_raw
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let custom = custom_raw
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .unwrap_or_else(|| json!({}));
                let mv = metadata_values(&meta, &overrides, &custom);
                devices.push(json!({
                    "key": format!("device:{dev}"),
                    "kind": "device",
                    "value": dev,
                    "count": cnt,
                    "device_make": mv.get("device_make").cloned().unwrap_or(Value::Null),
                    "device_model": mv.get("device_model").cloned().unwrap_or(Value::Null),
                }));
            }
        }
        devices.sort_by(|a, b| {
            let a_unk = a["value"].as_str() == Some("unknown");
            let b_unk = b["value"].as_str() == Some("unknown");
            a_unk
                .cmp(&b_unk)
                .then_with(|| {
                    a["device_make"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["device_make"].as_str().unwrap_or(""))
                })
                .then_with(|| {
                    a["device_model"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["device_model"].as_str().unwrap_or(""))
                })
        });

        let mut resolutions = Vec::new();
        for val in ["portrait", "landscape", "square", "4k", "unknown"] {
            let key = format!("resolution:{val}");
            let mut sql_params = Vec::new();
            let cond = match auto_group_sql(&key, &mut sql_params) {
                Ok(c) => c,
                Err(e) => return Ok(Err(e)),
            };
            let sql = format!(
                "SELECT COUNT(*) FROM videos WHERE deleted_at IS NULL AND status = 'ready' AND {cond}"
            );
            let cnt: i64 = conn.query_row(&sql, params_from_iter(sql_params), |r| r.get(0))?;
            if cnt > 0
                && let Ok(g) = group_json(&key, cnt, None)
            {
                resolutions.push(g);
            }
        }

        let unknown_date: i64 = conn.query_row(
            "SELECT COUNT(*) FROM videos WHERE deleted_at IS NULL AND status = 'ready' AND captured_at IS NULL",
            [],
            |r| r.get(0),
        )?;
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM videos WHERE deleted_at IS NULL AND status = 'ready'",
            [],
            |r| r.get(0),
        )?;

        Ok(Ok(json!({
            "years": years,
            "devices": devices,
            "resolutions": resolutions,
            "unknown_date": if unknown_date > 0 { group_json("date:unknown", unknown_date, None).ok() } else { None },
            "total": total,
        })))
    })??;
    Ok(Json(res))
}

async fn group_detail(
    State(state): State<AppState>,
    _auth: AuthUser,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    let mut sql_params = Vec::new();
    let cond = auto_group_sql(&key, &mut sql_params)?;
    let res = state.db.read(|conn| -> rusqlite::Result<ApiResult<Value>> {
        let count_sql = format!(
            "SELECT COUNT(*) FROM videos WHERE deleted_at IS NULL AND status = 'ready' AND {cond}"
        );
        let count: i64 = conn.query_row(&count_sql, params_from_iter(sql_params.iter()), |r| r.get(0))?;
        let sample_sql = format!(
            "SELECT {VIDEO_SELECT_COLS} FROM videos WHERE deleted_at IS NULL AND status = 'ready' AND {cond} ORDER BY id ASC LIMIT 1"
        );
        let sample = conn
            .query_row(&sample_sql, params_from_iter(sql_params.iter()), VideoRow::from_row)
            .optional()?;
        Ok(group_json(&key, count, sample.as_ref()))
    })??;
    Ok(Json(res))
}
