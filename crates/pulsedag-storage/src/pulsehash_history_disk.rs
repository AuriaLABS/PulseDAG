//! Read a single generation of the offline PulseHash header study.

use std::path::Path;

use pulsedag_core::header_v3::BlockHeaderV3;
use rocksdb::{Options, DB};
use serde::Deserialize;

pub mod maturity;

const RECORD_KEY: &str = "pulsehash-study-history-v1";
const MAX_RECORD_BYTES: usize = 128 * 1024;
const MAX_HEADERS: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PulseHashStudyHistoryV1 {
    generation: u64,
    tip: String,
    pub genesis: BlockHeaderV3,
    pub headers: Vec<BlockHeaderV3>,
}

/// Read an offline journal with the caller's independently expected generation and tip.
/// The daemon must verify the returned header hashes, proof of work and DAG before use.
pub fn read_pulsehash_study_history(
    path: &Path,
    expected_generation: u64,
    expected_tip: &str,
) -> Result<PulseHashStudyHistoryV1, String> {
    let db = DB::open_for_read_only(&Options::default(), path, false)
        .map_err(|error| format!("open PulseHash study database: {error}"))?;
    // One key contains all metadata and headers, so a reader sees one complete
    // value even when recovering a journal with multiple committed generations.
    let bytes = db
        .get_pinned(RECORD_KEY)
        .map_err(|error| format!("read PulseHash study history: {error}"))?
        .ok_or_else(|| "missing PulseHash study history record".to_owned())?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err("PulseHash study history exceeds the byte limit".to_owned());
    }
    let record: PulseHashStudyHistoryV1 = serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode PulseHash study history: {error}"))?;
    if expected_generation == 0 || record.generation != expected_generation {
        return Err("unexpected PulseHash study generation".to_owned());
    }
    if record.tip != expected_tip {
        return Err("unexpected PulseHash study tip".to_owned());
    }
    if record.headers.is_empty() || record.headers.len() > MAX_HEADERS {
        return Err("invalid PulseHash study header count".to_owned());
    }
    Ok(record)
}
