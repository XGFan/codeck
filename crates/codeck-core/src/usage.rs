//! claude's API requests as its OpenTelemetry `api_request` events report them, kept by the Host
//! in a JSONL ledger ([`LEDGER_FILE`], one [`ApiRequest`] per line). Some requests never reach a
//! transcript (`/btw`, title generation, compaction…); stats count them from the ledger, and a
//! request a transcript also records once, by request id ([`crate::stats::requests_sql`]).
//!
//! The index replays the ledger incrementally ([`ingest`]): `meta` keeps the offset read so far
//! with the file's identity, and a ledger that shrank or was replaced is read again from the start
//! (rows already in the index are kept, by request id).

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::error::CoreResult;
use crate::index::schema::HEAD_LEN;
use crate::model::SessionId;

/// File name of the ledger ([`crate::paths::usage_ledger_path`]).
pub const LEDGER_FILE: &str = "api-requests.jsonl";

/// `meta` key of the replay position: `<offset> <dev> <ino> <hash of the first bytes>`.
const META_KEY: &str = "usage_ledger";

/// One line of the ledger: an `api_request` event.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ApiRequest {
    /// Unix milliseconds.
    pub ts_ms: i64,
    pub session_id: String,
    pub request_id: String,
    /// What the request was for: `side_question` (`/btw`), `compact`, …
    pub query_source: Option<String>,
    /// The prompt it worked on: the transcript's `promptId`, a turn's `prompt_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    pub model: Option<String>,
    /// Optional pricing alias; the provider's model remains the label in stats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_model: Option<String>,
    /// Claude Code's estimate, not a bill or a transcript's historical `costUSD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: Option<i64>,
    /// Every cache write (5-minute and 1-hour).
    pub cache_creation_tokens: Option<i64>,
    /// The 1-hour part of `cache_creation_tokens`.
    pub cache_creation_1h_tokens: Option<i64>,
    /// From the request to the end of its reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    /// From the request to the first event of its reply, which comes before the first token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<i64>,
    pub fast: bool,
}

impl ApiRequest {
    /// How long the reply took to write, thinking included.
    fn output_ms(&self) -> Option<i64> {
        Some(self.duration_ms? - self.ttft_ms?)
    }
}

/// Adds the ledger's requests from where the last call stopped up to its last complete line to
/// `api_requests`; returns the Sessions of the requests added. A missing ledger adds nothing; a line
/// that does not parse, or lacks a request or Session id, is skipped.
pub(crate) fn ingest(conn: &Connection, ledger: &Path) -> CoreResult<Vec<SessionId>> {
    let file = match File::open(ledger) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let stat = file.metadata()?;
    let stored: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [META_KEY], |r| {
            r.get(0)
        })
        .optional()?;
    let fields: Vec<u64> = stored
        .iter()
        .flat_map(|v| v.split(' '))
        .filter_map(|f| f.parse().ok())
        .collect();
    let start = match fields[..] {
        [offset, dev, ino, head]
            if (dev, ino) == (stat.dev(), stat.ino())
                && offset <= stat.len()
                && head_hash(&file, offset).is_ok_and(|h| h == head) =>
        {
            offset
        }
        _ => 0,
    };
    let mut reader = BufReader::new(&file);
    reader.seek(SeekFrom::Start(start))?;
    let mut insert = conn.prepare_cached(
        "INSERT INTO api_requests(request_id, session_id, ts_ms, model, in_tok, out_tok, cr_tok, cc_tok,
            cc1h_tok, fast, canonical_model, estimated_cost, prompt_id, ttft_ms, output_ms, cost)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
            coalesce(cv_cost(?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL),
                     cv_cost(?11, ?5, ?6, ?7, ?8, ?9, ?10, NULL), ?12))
         ON CONFLICT(request_id) DO NOTHING",
    )?;
    let mut offset = start;
    let mut line = Vec::new();
    let mut unreadable = 0;
    let mut sessions = BTreeSet::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        // The end, or a line still being written.
        if line.last() != Some(&b'\n') {
            break;
        }
        offset += n as u64;
        let Ok(r) = serde_json::from_slice::<ApiRequest>(&line) else {
            unreadable += 1;
            continue;
        };
        if r.request_id.is_empty() || r.session_id.is_empty() {
            continue;
        }
        let added = insert.execute(params![
            r.request_id,
            r.session_id,
            r.ts_ms,
            r.model.as_ref().or(r.canonical_model.as_ref()),
            r.input_tokens,
            r.output_tokens,
            r.cache_read_tokens.unwrap_or(0),
            r.cache_creation_tokens.unwrap_or(0),
            r.cache_creation_1h_tokens.unwrap_or(0),
            r.fast,
            r.canonical_model,
            r.estimated_cost_usd,
            r.prompt_id,
            r.ttft_ms,
            r.output_ms(),
        ])?;
        if added > 0 {
            sessions.insert(r.session_id);
        }
    }
    if unreadable > 0 {
        tracing::warn!(ledger = %ledger.display(), "usage ledger: skipped {unreadable} unreadable lines");
    }
    let position = format!(
        "{offset} {} {} {}",
        stat.dev(),
        stat.ino(),
        head_hash(&file, offset)?
    );
    if stored.as_deref() != Some(position.as_str()) {
        conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
            params![META_KEY, position],
        )?;
    }
    Ok(sessions.into_iter().collect())
}

/// FNV-1a of the file's first `min(len, HEAD_LEN)` bytes: tells a rewritten ledger from the one read.
fn head_hash(file: &File, len: u64) -> std::io::Result<u64> {
    let mut buf = vec![0; len.min(HEAD_LEN as u64) as usize];
    file.read_exact_at(&mut buf, 0)?;
    Ok(buf.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    }))
}
