//! Parse FFprobe's microsecond timestamps without building Python dictionaries per frame.
use pyo3::{exceptions::PyValueError, prelude::*};
use serde::Deserialize;

#[derive(Deserialize)]
struct Probe<'a> {
    #[serde(borrow)]
    frames: Vec<Frame<'a>>,
    #[serde(borrow)]
    format: Option<Format<'a>>,
}

#[derive(Deserialize)]
struct Format<'a> {
    start_time: Option<&'a str>,
}

#[derive(Deserialize)]
struct Frame<'a> {
    best_effort_timestamp_time: Option<&'a str>,
    key_frame: Option<u8>,
}

// Accept only the ordinary decimal FFprobe domain. Unusual precision or extreme
// epochs are delegated to the Python implementation to retain round(x, 6).
fn micros(text: &str) -> Option<i64> {
    let negative = text.starts_with('-');
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if fraction.len() > 6 || !fraction.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let seconds = whole.parse::<u32>().ok()?;
    if seconds > 100_000_000 {
        return None;
    }
    let mut value = i64::from(seconds) * 1_000_000;
    if !fraction.is_empty() {
        value += fraction.parse::<i64>().ok()? * 10_i64.pow(6 - fraction.len() as u32);
    }
    Some(if negative { -value } else { value })
}

fn parse(raw: &[u8]) -> Result<(Vec<f64>, Vec<f64>), &'static str> {
    let probe: Probe =
        serde_json::from_slice(raw).map_err(|_| "unsupported FFprobe JSON structure")?;
    let start = micros(probe.format.and_then(|f| f.start_time).unwrap_or("0"))
        .ok_or("unsupported FFprobe start time")?;
    let mut frames = Vec::with_capacity(probe.frames.len());
    let mut keys = Vec::new();
    for frame in probe.frames {
        let Some(raw) = frame.best_effort_timestamp_time else {
            continue;
        };
        let pts = micros(raw).ok_or("unsupported FFprobe frame timestamp")? - start;
        if pts >= 0 {
            let seconds = pts as f64 / 1_000_000.0;
            frames.push(seconds);
            if frame.key_frame == Some(1) {
                keys.push(seconds);
            }
        }
    }
    for values in [&mut frames, &mut keys] {
        values.sort_unstable_by(f64::total_cmp);
        values.dedup();
    }
    Ok((frames, keys))
}

#[pyfunction]
fn parse_timing(py: Python<'_>, raw: &[u8]) -> PyResult<(Vec<f64>, Vec<f64>)> {
    py.allow_threads(|| parse(raw))
        .map_err(PyValueError::new_err)
}

mod media;

#[pyfunction]
#[pyo3(signature = (bind="127.0.0.1:0"))]
fn serve_media(py: Python<'_>, bind: &str) -> PyResult<()> {
    Ok(py.allow_threads(|| media::serve(bind))?)
}

#[pymodule]
fn reelvault_native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(serve_media, m)?)?;
    m.add_function(wrap_pyfunction!(parse_timing, m)?)
}
