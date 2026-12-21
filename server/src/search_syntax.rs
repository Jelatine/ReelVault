//! Typed search syntax parser (`tag:`, `rating:`, `duration:`) and virtual auto-group parser.

use rusqlite::types::Value as SqlValue;

use crate::error::{ApiError, ApiResult};

#[derive(Debug, Clone, PartialEq)]
pub enum CmpOp {
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
}

impl CmpOp {
    pub fn as_sql(&self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Lt => "<",
            Self::Le => "<=",
        }
    }
}

#[derive(Debug, Clone)]
pub enum SearchFilter {
    Tag(String),
    Rating(CmpOp, f64),
    Duration(CmpOp, f64),
}

#[derive(Debug, Default)]
pub struct ParsedSearch {
    pub terms: Vec<String>,
    pub filters: Vec<SearchFilter>,
    pub tag_spans: Vec<(usize, usize, String)>,
}

fn invalid_token(token: &str) -> ApiError {
    let short: String = token.chars().take(160).collect();
    ApiError::bad_request(
        &format!("搜索条件无效：{short}。请检查标签、评分或时长语法。"),
        "search_syntax_invalid",
    )
    .with_param("token", short)
}

fn parse_number_filter(value: &str, is_rating: bool) -> Option<(CmpOp, f64)> {
    let (op, rest) = if let Some(r) = value.strip_prefix(">=") {
        (CmpOp::Ge, r)
    } else if let Some(r) = value.strip_prefix("<=") {
        (CmpOp::Le, r)
    } else if let Some(r) = value.strip_prefix('>') {
        (CmpOp::Gt, r)
    } else if let Some(r) = value.strip_prefix('<') {
        (CmpOp::Lt, r)
    } else if let Some(r) = value.strip_prefix('=') {
        (CmpOp::Eq, r)
    } else {
        (CmpOp::Eq, value)
    };

    if rest.is_empty() {
        return None;
    }
    let last = rest.chars().last()?;
    let (digits, mult, has_unit) = match last.to_ascii_lowercase() {
        's' => (&rest[..rest.len() - 1], 1.0, true),
        'm' => (&rest[..rest.len() - 1], 60.0, true),
        'h' => (&rest[..rest.len() - 1], 3600.0, true),
        _ => (rest, 1.0, false),
    };
    if digits.is_empty() {
        return None;
    }
    if is_rating && (has_unit || digits.contains('.')) {
        return None;
    }
    let mut dots = 0;
    for b in digits.bytes() {
        if b == b'.' {
            dots += 1;
        } else if !b.is_ascii_digit() {
            return None;
        }
    }
    if dots > 1 || digits.starts_with('.') || digits.ends_with('.') {
        return None;
    }
    let num: f64 = digits.parse().ok()?;
    let scaled = num * mult;
    if !scaled.is_finite() || scaled > (i64::MAX as f64) {
        return None;
    }
    if is_rating && scaled > 5.0 {
        return None;
    }
    Some((op, scaled))
}

pub fn parse_search(query: &str) -> ApiResult<ParsedSearch> {
    let mut result = ParsedSearch::default();
    let bytes = query.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        let rest = &query[pos..];
        let Some(first) = rest.chars().next() else {
            break;
        };
        if first.is_whitespace() {
            pos += first.len_utf8();
            continue;
        }
        let start = pos;
        let lower_prefix = if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("tag:") {
            Some(("tag", 4))
        } else if rest.len() >= 7 && rest[..7].eq_ignore_ascii_case("rating:") {
            Some(("rating", 7))
        } else if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case("duration:") {
            Some(("duration", 9))
        } else {
            None
        };

        let Some((kind, plen)) = lower_prefix else {
            while pos < bytes.len() {
                let ch = query[pos..].chars().next().unwrap();
                if ch.is_whitespace() {
                    break;
                }
                pos += ch.len_utf8();
            }
            result.terms.push(query[start..pos].to_string());
            continue;
        };

        pos += plen;
        let value = if pos < bytes.len() && bytes[pos] == b'"' {
            pos += 1;
            let mut val = String::new();
            let mut closed = false;
            while pos < bytes.len() {
                let ch = query[pos..].chars().next().unwrap();
                pos += ch.len_utf8();
                if ch == '"' {
                    closed = true;
                    break;
                }
                if ch == '\\' && pos < bytes.len() && matches!(bytes[pos], b'"' | b'\\') {
                    val.push(bytes[pos] as char);
                    pos += 1;
                } else {
                    val.push(ch);
                }
            }
            if !closed
                || (pos < bytes.len() && !query[pos..].chars().next().unwrap().is_whitespace())
            {
                return Err(invalid_token(&query[start..]));
            }
            val
        } else {
            let begin = pos;
            while pos < bytes.len() {
                let ch = query[pos..].chars().next().unwrap();
                if ch.is_whitespace() {
                    break;
                }
                pos += ch.len_utf8();
            }
            query[begin..pos].to_string()
        };

        let token = &query[start..pos];
        match kind {
            "tag" => {
                if value.trim().is_empty() || value.chars().count() > 64 {
                    return Err(invalid_token(token));
                }
                result.filters.push(SearchFilter::Tag(value.clone()));
                result.tag_spans.push((start, pos, value));
            }
            "rating" => {
                let Some((op, num)) = parse_number_filter(&value, true) else {
                    return Err(invalid_token(token));
                };
                result.filters.push(SearchFilter::Rating(op, num));
            }
            "duration" => {
                let Some((op, num)) = parse_number_filter(&value, false) else {
                    return Err(invalid_token(token));
                };
                result.filters.push(SearchFilter::Duration(op, num));
            }
            _ => unreachable!(),
        }
    }

    Ok(result)
}

pub fn rename_query_tag(query: &str, old: &str, new: &str) -> String {
    let Ok(parsed) = parse_search(query) else {
        return query.to_string();
    };
    let mut out = query.to_string();
    for (start, end, name) in parsed.tag_spans.into_iter().rev() {
        if name == old {
            let quoted = serde_json::to_string(new).unwrap_or_else(|_| format!("\"{new}\""));
            out.replace_range(start..end, &format!("tag:{quoted}"));
        }
    }
    out
}

pub fn parse_auto_group(key: &str) -> ApiResult<(&str, &str)> {
    let Some((kind, value)) = key.split_once(':') else {
        return Err(ApiError::bad_request(
            "无效的自动分组条件",
            "auto_group_invalid",
        ));
    };
    let valid = match kind {
        "year" => {
            value.len() == 4
                && value.bytes().all(|b| b.is_ascii_digit())
                && value.parse::<u16>().is_ok_and(|y| (1..=9999).contains(&y))
        }
        "month" => {
            value.len() == 7
                && value.as_bytes()[4] == b'-'
                && value[..4].parse::<u16>().is_ok_and(|y| y > 0)
                && value[5..]
                    .parse::<u8>()
                    .is_ok_and(|m| (1..=12).contains(&m))
        }
        "device" => {
            value == "unknown"
                || (value.len() == 64
                    && value
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        }
        "resolution" => matches!(
            value,
            "portrait" | "landscape" | "square" | "4k" | "unknown"
        ),
        "date" => value == "unknown",
        _ => false,
    };
    if !valid {
        return Err(ApiError::bad_request(
            "无效的自动分组条件",
            "auto_group_invalid",
        ));
    }
    Ok((kind, value))
}

pub fn auto_group_sql(key: &str, params: &mut Vec<SqlValue>) -> ApiResult<String> {
    let (kind, value) = parse_auto_group(key)?;
    match kind {
        "year" => {
            params.push(SqlValue::Text(value.to_string()));
            Ok("strftime('%Y', videos.captured_at) = ?".to_string())
        }
        "month" => {
            params.push(SqlValue::Text(value.to_string()));
            Ok("strftime('%Y-%m', videos.captured_at) = ?".to_string())
        }
        "date" => Ok("videos.captured_at IS NULL".to_string()),
        "device" => {
            params.push(SqlValue::Text(value.to_string()));
            Ok("reelvault_device(videos.meta, videos.metadata_overrides) = ?".to_string())
        }
        "resolution" => match value {
            "unknown" => Ok("(videos.width <= 0 OR videos.height <= 0)".to_string()),
            "portrait" => Ok("(videos.width > 0 AND videos.height > 0 AND videos.height > videos.width)".to_string()),
            "landscape" => Ok("(videos.width > 0 AND videos.height > 0 AND videos.width > videos.height)".to_string()),
            "square" => Ok("(videos.width > 0 AND videos.height > 0 AND videos.width = videos.height)".to_string()),
            "4k" => Ok("(videos.width > 0 AND videos.height > 0 AND MIN(videos.width, videos.height) >= 2160)".to_string()),
            _ => unreachable!(),
        },
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_auto_group, parse_search, rename_query_tag};

    #[test]
    fn parses_typed_rules_and_keywords() {
        let p = parse_search(r#"tag:"日本 旅行" rating:>=4 duration:>10m vlog"#).unwrap();
        assert_eq!(p.terms, vec!["vlog"]);
        assert_eq!(p.filters.len(), 3);
        let renamed = rename_query_tag(r#"tag:旧标签 2026"#, "旧标签", "新 标签");
        assert_eq!(renamed, r#"tag:"新 标签" 2026"#);
    }

    #[test]
    fn validates_auto_group_keys() {
        assert_eq!(parse_auto_group("year:2026").unwrap(), ("year", "2026"));
        assert_eq!(
            parse_auto_group("month:2026-12").unwrap(),
            ("month", "2026-12")
        );
        assert_eq!(
            parse_auto_group("resolution:4k").unwrap(),
            ("resolution", "4k")
        );
        assert!(parse_auto_group("month:2026-13").is_err());
    }
}
