//! Process Files: `<claude config>/sessions/<pid>.json` written by every running Claude Code.
//! The struct and the liveness check (pid plus `procStart`) are the transcript crate's.

use std::path::Path;
use std::time::SystemTime;

use serde::Deserialize;
pub use transcript::live::{ProcessFile, is_alive};

use crate::locate::Roots;

/// What a Process File says about background Sessions (the agents page, 2.1.318): a background
/// claude has `kind: "bg"` and its `jobId` (a spare one, kept ready by the daemon, also
/// `spare: true`); the Pane's claude whose conversation moved to the background has `parkedJobId`,
/// the job that conversation runs as (docs/probes.md).
#[derive(Deserialize, Debug, Clone, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub job_id: Option<String>,
    #[serde(default)]
    pub parked_job_id: Option<String>,
    #[serde(default)]
    pub spare: Option<bool>,
}

impl Job {
    /// A live background claude running job `job` (not a spare waiting to be claimed).
    pub fn runs(&self, pf: &ProcessFile, job: &str) -> bool {
        self.kind.as_deref() == Some("bg")
            && self.job_id.as_deref() == Some(job)
            && self.spare != Some(true)
            && is_alive(pf)
    }
}

/// Combined single-pass wire representation of [`ProcessFile`] + [`Job`] (avoids both a second
/// `serde_json::from_slice` pass and `#[serde(flatten)]` buffering overhead).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProcessFile {
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    proc_start: Option<String>,
    #[serde(default)]
    waiting_for: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    job_id: Option<String>,
    #[serde(default)]
    parked_job_id: Option<String>,
    #[serde(default)]
    spare: Option<bool>,
}

impl RawProcessFile {
    fn into_parts(self) -> (ProcessFile, Job) {
        (
            ProcessFile {
                pid: self.pid,
                session_id: self.session_id,
                status: self.status,
                proc_start: self.proc_start,
                waiting_for: self.waiting_for,
                cwd: self.cwd,
                version: self.version,
            },
            Job {
                kind: self.kind,
                job_id: self.job_id,
                parked_job_id: self.parked_job_id,
                spare: self.spare,
            },
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let m = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let ino = {
            use std::os::unix::fs::MetadataExt;
            m.ino()
        };
        Some(FileStamp {
            len: m.len(),
            modified: m.modified().ok(),
            #[cfg(unix)]
            ino,
        })
    }
}

#[derive(Debug, Clone)]
struct CachedEntry {
    pid: u32,
    stamp: FileStamp,
    pf: ProcessFile,
    job: Job,
}

/// Metadata-keyed cache for a single `<pid>.json` Process File so unchanged ticks skip `read()`
/// and JSON parsing while preserving liveness checks.
#[derive(Debug, Default)]
pub struct ProcfileCache {
    entry: Option<CachedEntry>,
}

impl ProcfileCache {
    pub fn invalidate(&mut self) {
        self.entry = None;
    }

    /// Reads `<pid>.json` using the metadata cache (`len`, `modified`, Unix `ino`).
    /// Returns `Some((changed, &ProcessFile, &Job))`, where `changed` is `false` on a cache hit.
    pub fn read_with_job(&mut self, roots: &Roots, pid: u32) -> Option<(bool, &ProcessFile, &Job)> {
        let path = roots.sessions_dir().join(format!("{pid}.json"));
        let Some(stamp) = FileStamp::of(&path) else {
            self.entry = None;
            return None;
        };
        if self
            .entry
            .as_ref()
            .is_some_and(|e| e.pid == pid && e.stamp == stamp)
        {
            let e = self.entry.as_ref()?;
            return Some((false, &e.pf, &e.job));
        }
        let Some((pf, job)) = std::fs::read(&path).ok().and_then(|b| parse(&b)) else {
            self.entry = None;
            return None;
        };
        self.entry = Some(CachedEntry {
            pid,
            stamp,
            pf,
            job,
        });
        let e = self.entry.as_ref()?;
        Some((true, &e.pf, &e.job))
    }

    /// Cached equivalent of [`job_process_at`]: skips rereading unchanged files while always
    /// verifying [`Job::runs`] (including [`is_alive`]) so dead PIDs never stay cached as live.
    pub fn job_process_at(
        &mut self,
        roots: &Roots,
        pid: u32,
        job: &str,
    ) -> Option<(bool, &ProcessFile)> {
        let (changed, runs, alive) = {
            let (changed, pf, j) = self.read_with_job(roots, pid)?;
            (
                changed,
                j.runs(pf, job) && pf.pid == Some(pid),
                is_alive(pf),
            )
        };
        if runs {
            return Some((changed, &self.entry.as_ref()?.pf));
        }
        if !alive {
            self.entry = None;
        }
        None
    }
}

pub fn read(roots: &Roots, pid: u32) -> Option<ProcessFile> {
    read_with_job(roots, pid).map(|(pf, _)| pf)
}

/// The Process File of `pid` with its [`Job`] fields.
pub fn read_with_job(roots: &Roots, pid: u32) -> Option<(ProcessFile, Job)> {
    parse(&std::fs::read(roots.sessions_dir().join(format!("{pid}.json"))).ok()?)
}

fn parse(bytes: &[u8]) -> Option<(ProcessFile, Job)> {
    serde_json::from_slice::<RawProcessFile>(bytes)
        .ok()
        .map(RawProcessFile::into_parts)
}

/// Every Process File with its [`Job`] fields.
pub fn all_with_job(roots: &Roots) -> Vec<(ProcessFile, Job)> {
    let Ok(rd) = std::fs::read_dir(roots.sessions_dir()) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
        .filter_map(|e| parse(&std::fs::read(e.path()).ok()?))
        .collect()
}

/// The Process File of `pid` while it still runs job `job` (see [`Job::runs`]): not a pid reused
/// by another process, nor a Process File left by another claude on the same pid.
pub fn job_process_at(roots: &Roots, pid: u32, job: &str) -> Option<ProcessFile> {
    let (pf, j) = read_with_job(roots, pid)?;
    (j.runs(&pf, job) && pf.pid == Some(pid)).then_some(pf)
}

/// The live background claude running job `job` (see [`Job::runs`]). Its pid changes when the
/// job is stopped and opened again.
pub fn job_process(roots: &Roots, job: &str) -> Option<ProcessFile> {
    all_with_job(roots)
        .into_iter()
        .find_map(|(pf, j)| j.runs(&pf, job).then_some(pf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_pass_parse_matches_two_pass_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let roots = Roots {
            toh_state: None,
            claude_config: dir.path().to_path_buf(),
        };

        // Full payload with all ProcessFile + Job fields + unknown extra field.
        let full = br#"{
            "pid": 4242,
            "sessionId": "sid-1",
            "status": "waiting",
            "procStart": "Wed Oct  7 09:34:56 2026",
            "waitingFor": "permission",
            "cwd": "/work/app",
            "version": "2.1.358",
            "kind": "bg",
            "jobId": "job-1",
            "parkedJobId": "parked-1",
            "spare": false,
            "unknownExtra": 123
        }"#;
        std::fs::write(sessions.join("4242.json"), full).unwrap();
        let (pf, job) = read_with_job(&roots, 4242).unwrap();
        let two_pass_pf: ProcessFile = serde_json::from_slice(full).unwrap();
        let two_pass_job: Job = serde_json::from_slice(full).unwrap();
        assert_eq!(pf, two_pass_pf);
        assert_eq!(job, two_pass_job);

        // Minimal payload verifies defaults.
        let minimal = br#"{}"#;
        std::fs::write(sessions.join("4243.json"), minimal).unwrap();
        let (pf, job) = read_with_job(&roots, 4243).unwrap();
        assert_eq!(pf, serde_json::from_slice::<ProcessFile>(minimal).unwrap());
        assert_eq!(job, serde_json::from_slice::<Job>(minimal).unwrap());

        // Invalid JSON returns None.
        std::fs::write(sessions.join("4244.json"), b"not-json").unwrap();
        assert!(read_with_job(&roots, 4244).is_none());
    }

    #[test]
    fn procfile_cache_skips_unchanged_and_rechecks_liveness() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let roots = Roots {
            toh_state: None,
            claude_config: dir.path().to_path_buf(),
        };
        let me = std::process::id();
        let path = sessions.join(format!("{me}.json"));
        let write = |status: &str, job_id: &str| {
            let body = serde_json::json!({
                "pid": me,
                "sessionId": "sid-bg",
                "status": status,
                "kind": "bg",
                "jobId": job_id,
            })
            .to_string();
            // Atomic rename guarantees a new inode even within the same filesystem timestamp tick.
            let tmp = sessions.join(format!("{me}.json.tmp"));
            std::fs::write(&tmp, body).unwrap();
            std::fs::rename(&tmp, &path).unwrap();
        };

        write("idle", "job-a");
        let mut cache = ProcfileCache::default();
        let (changed, pf, job) = cache.read_with_job(&roots, me).unwrap();
        assert!(changed);
        assert_eq!(pf.status.as_deref(), Some("idle"));
        assert_eq!(job.job_id.as_deref(), Some("job-a"));

        // Second read with identical metadata is a cache hit.
        let (changed, pf, _) = cache.read_with_job(&roots, me).unwrap();
        assert!(!changed);
        assert_eq!(pf.status.as_deref(), Some("idle"));

        // Cached job_process_at hits cache and verifies liveness.
        let (changed, pf) = cache.job_process_at(&roots, me, "job-a").unwrap();
        assert!(!changed);
        assert_eq!(pf.pid, Some(me));
        assert!(cache.job_process_at(&roots, me, "other-job").is_none());

        // Atomic replacement changes inode/len and refreshes the cache.
        write("busy", "job-a");
        let (changed, pf) = cache.job_process_at(&roots, me, "job-a").unwrap();
        assert!(changed);
        assert_eq!(pf.status.as_deref(), Some("busy"));

        // Dead PID is never returned as live by job_process_at.
        let dead_pid = 999_999u32;
        std::fs::write(
            sessions.join(format!("{dead_pid}.json")),
            serde_json::json!({
                "pid": dead_pid,
                "sessionId": "sid-dead",
                "kind": "bg",
                "jobId": "job-a",
            })
            .to_string(),
        )
        .unwrap();
        assert!(cache.job_process_at(&roots, dead_pid, "job-a").is_none());

        // Missing file clears cache and returns None.
        std::fs::remove_file(&path).unwrap();
        assert!(cache.read_with_job(&roots, me).is_none());
    }
}
