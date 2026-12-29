//! CoDeck's Host (ADR-0011): the runtime around `codeck_core::Engine` (background worker, watcher, Live
//! polling, settings, prices, ccrpc) and the one method table both the desktop app and the daemon serve.
//! No tauri here: events go to an `EventSink`, paths come from `HostConfig`.

pub mod attention;
pub mod awake;
pub mod ccrpc;
mod claude_probe;
pub mod commands;
pub mod connect;
pub mod events;
mod haa;
mod keepalive;
pub mod lan;
mod methods;
pub mod otel;
mod plan_usage;
pub mod prices;
pub mod settings;
mod slash_catalog;
mod slash_view;
pub mod state;
pub mod watcher;
pub mod worker;

#[cfg(test)]
#[path = "../../codeck-core/tests/common/fixtures.rs"]
mod fixtures;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use codeck_core::{CoreResult, paths};

pub use crate::events::{EventSink, HostEvent};
pub use crate::methods::dispatch;
use crate::state::{AppState, open_engine};

/// The types the method table names (`for_each_method!` expands to `$crate::types::…`).
pub mod types {
    pub use crate::attention::NotifyInfo;
    pub use crate::ccrpc::relay::{AnalyzerRecords, AnalyzerTest};
    pub use crate::ccrpc::{AnalyzerInfo, CcrpcInfo};
    pub use crate::lan::{LanStatus, PairedDevice, PairingOffer};
    pub use crate::settings::{LaunchRule, NotifySettings, SidebarProject};
    pub use codeck_core::model::*;
}

/// Shows a path in the file manager, or opens it; `Err` is why not.
pub type PathAction = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// Where a Host keeps its state, and what it can do on the machine it runs on.
pub struct HostConfig {
    /// The index and the cached price list.
    pub cache_dir: PathBuf,
    /// settings.json.
    pub settings_path: PathBuf,
    /// ccrpc's logs; `None` = `~/Library/Logs/dev.joy.codeck/ccrpc` under the login shell's `HOME`.
    pub ccrpc_logs: Option<PathBuf>,
    /// Pasted images; `None` = `~/Library/Caches/dev.joy.codeck/images` under the login shell's `HOME`.
    pub images: Option<PathBuf>,
    /// Data root over the settings' (`--data-root`); `None` = settings > `$CLAUDE_CONFIG_DIR` > `~/.claude`.
    pub data_root: Option<PathBuf>,
    /// Read-only agy data root, for haa Worker conversations read by id (ADR-0021); defaults to `$CODECK_AGY_ROOT` > `~/.gemini/antigravity-cli`.
    pub agy_root: PathBuf,
    /// Read-only haa home directory; defaults to `$CODECK_HAA_HOME` > `~/.haa`.
    pub haa_home: PathBuf,
    /// Read-only codex data root, for the conversations of haa Workers that ran on codex; defaults to
    /// `$CODECK_CODEX_ROOT` > `~/.codex`.
    pub codex_root: PathBuf,
    /// Read-only pi agent directory, likewise for pi; defaults to `$CODECK_PI_ROOT` > `~/.pi/agent`.
    pub pi_root: PathBuf,
    /// `reveal_session_file`; `None` = not available on this Host.
    pub reveal_path: Option<PathAction>,
    /// `ccrpc_open_analyzer_records`; `None` = not available on this Host.
    pub open_path: Option<PathAction>,
    /// Reduce ccrpc's lines to Connect state in the Host (ADR-0011): the `connect_*` / `ccrpc_ls` methods and
    /// `ConnectState` events. The desktop app's front end keeps its own state, but the Host folds there too, so that
    /// turning LAN access on finds the connections it already has (ADR-0012).
    pub track_connect: bool,
    /// Keep `ccrpc ls --json --watch` running from the start (the daemon). Not the desktop app: it runs a login shell,
    /// which must wait for the first ccrpc command there; its watch runs while LAN access is on.
    pub keep_ls_watch: bool,
    /// Can serve the LAN when 「局域网访问」 says so (the desktop app; the daemon has its own listeners).
    pub lan: Option<lan::LanConfig>,
    /// Download LiteLLM's price list at start (tests turn it off); the periodic refresh runs regardless.
    pub refresh_prices: bool,
    /// The Mac's notifications (the desktop app as a bundle); `None`: this Host has none, it only pushes to the
    /// iPhone (ADR-0019).
    pub notifier: Option<Arc<dyn attention::Notifier>>,
    /// Receive claude's OpenTelemetry logs on `127.0.0.1:<port>` (ADR-0024); `None`: not at all, 0: on any free port
    /// (tests). The ledger is replayed either way.
    pub otel_port: Option<u16>,
}

impl HostConfig {
    /// The desktop app's directories (`dev.joy.codeck` under Caches, Application Support and Logs).
    pub fn desktop() -> Self {
        HostConfig {
            cache_dir: paths::default_cache_dir(),
            settings_path: settings::default_settings_path(),
            ccrpc_logs: None,
            images: None,
            data_root: None,
            agy_root: paths::resolve_agy_root(),
            haa_home: paths::resolve_haa_home(),
            codex_root: paths::resolve_codex_root(),
            pi_root: paths::resolve_pi_root(),
            reveal_path: None,
            open_path: None,
            track_connect: false,
            keep_ls_watch: false,
            lan: None,
            refresh_prices: true,
            notifier: None,
            otel_port: None,
        }
    }
}

pub struct Host {
    /// What the methods, which only get `&self`, hand to the LAN listeners.
    me: Weak<Host>,
    state: Arc<AppState>,
    ccrpc: ccrpc::CcrpcState,
    haa: haa::HaaState,
    haa_lan: haa::LanHaa,
    worker_files: watcher::WorkerFilesHandle,
    plan_usage: plan_usage::PlanUsageState,
    slash: slash_catalog::SlashCatalog,
    /// With `track_connect`.
    connect: Option<Arc<connect::ConnectHub>>,
    lan: lan::LanService,
    events: EventSink,
    config: HostConfig,
    keep_alive: keepalive::KeepAliveState,
    attention: Arc<attention::Attention>,
    otel: otel::Otel,
}

impl Host {
    /// Opens the Engine, starts the worker (watcher, then a full scan and the text backlog), a price refresh and
    /// the OTel receiver. One Host per process: the settings path and the OTel endpoint are process-wide.
    pub fn start(config: HostConfig, events: EventSink) -> CoreResult<Arc<Host>> {
        settings::set_path(config.settings_path.clone());
        // The notifications follow the Live Sessions as they are reported.
        let attention = Arc::new(attention::Attention::new(config.notifier.clone()));
        let events: EventSink = {
            let (a, events) = (attention.clone(), events);
            Arc::new(move |e: HostEvent| {
                if let HostEvent::LiveChanged(l) = &e {
                    a.on_live(l);
                }
                events(e)
            })
        };
        let data_root = config
            .data_root
            .clone()
            .or_else(|| settings::load().data_root.map(PathBuf::from));
        let probe_cwd = match plan_usage::prepare_dir(&config.cache_dir) {
            Ok(dir) => Some(dir),
            Err(e) => {
                tracing::warn!("plan-usage probe dir unavailable: {e}");
                None
            }
        };
        // The headless claude probes (usage, slash commands): no Live Sessions, wherever they run.
        let probe_pids = codeck_core::ProbePids::default();
        let engine = open_engine(
            data_root.as_deref(),
            config.agy_root.clone(),
            config.haa_home.clone(),
            [config.codex_root.clone(), config.pi_root.clone()],
            config.cache_dir.clone(),
            probe_cwd.clone(),
            probe_pids.clone(),
        )?;
        let usage_ledger =
            paths::usage_ledger_path(config.settings_path.parent().unwrap_or(Path::new("")));
        let (jobs, rx, backlog_cancel) = worker::channel();
        let state = Arc::new(AppState::new(engine, jobs.clone()));
        let worker_files = worker::spawn(
            state.clone(),
            events.clone(),
            worker::WorkerPaths {
                agy_root: config.agy_root.clone(),
                haa_home: config.haa_home.clone(),
                codex_root: config.codex_root.clone(),
                pi_root: config.pi_root.clone(),
                cache_dir: config.cache_dir.clone(),
                ignore_live_cwd: probe_cwd.clone(),
                probe_pids: probe_pids.clone(),
                usage_ledger: usage_ledger.clone(),
            },
            rx,
            backlog_cancel,
        );
        let worker_files_control = worker_files.control();
        // Starts the watcher, then FullScan -> TextBacklog.
        jobs.send(worker::Job::SetRoot);
        if config.refresh_prices {
            jobs.send(worker::Job::RefreshPrices);
        }
        let ccrpc = ccrpc::CcrpcState::new(config.ccrpc_logs.clone(), config.images.clone());
        let connect = config.track_connect.then(|| {
            let hub = connect::ConnectHub::new(events.clone(), ccrpc.writer());
            hub.set_auto_continue(settings::load().auto_continue());
            if config.keep_ls_watch {
                ccrpc.keep_watching(hub.clone(), events.clone());
            }
            hub
        });
        let keep_alive = keepalive::KeepAliveState::load(config.cache_dir.join("keepalive.json"));
        let otel = otel::Otel::start(config.otel_port, usage_ledger, jobs.clone());
        let host = Arc::new_cyclic(|me| Host {
            me: me.clone(),
            state,
            ccrpc,
            haa: haa::HaaState::new(worker_files_control.clone()),
            haa_lan: haa::LanHaa::new(worker_files_control),
            worker_files,
            plan_usage: plan_usage::PlanUsageState::new(probe_cwd.clone(), probe_pids.clone()),
            slash: slash_catalog::SlashCatalog::new(probe_cwd, probe_pids),
            connect,
            lan: lan::LanService::default(),
            events,
            config,
            keep_alive,
            attention: attention.clone(),
            otel,
        });
        keepalive::spawn(Arc::downgrade(&host));
        attention::spawn(Arc::downgrade(&host), attention.woken());
        Ok(host)
    }

    /// Emits a HostEvent through this Host's event sink.
    pub(crate) fn emit_event(&self, event: HostEvent) {
        (self.events)(event);
    }

    /// Where this Host receives claude's OpenTelemetry logs; `None` when it does not.
    pub fn otel_endpoint(&self) -> Option<String> {
        self.otel.endpoint().map(String::from)
    }

    /// Closes every ccrpc (the process is quitting); the Sessions themselves keep running.
    pub fn shutdown(&self) {
        self.otel.shutdown();
        self.plan_usage.shutdown();
        self.slash.shutdown();
        self.haa.stop();
        self.haa_lan.stop();
        self.worker_files.shutdown();
        if let Some(hub) = &self.connect {
            hub.stop();
        }
        self.ccrpc.disconnect_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn idle_host_does_not_poll_codex_and_shuts_down_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let codex_root = tmp.path().join("codex");
        let day = codex_root.join("sessions/2026/11/28");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-11-28T10-00-00-01a2-aaaa.jsonl"),
            "1\n",
        )
        .unwrap();

        let config = HostConfig {
            cache_dir: tmp.path().join("cache"),
            settings_path: tmp.path().join("settings.json"),
            ccrpc_logs: Some(tmp.path().join("ccrpc-logs")),
            images: Some(tmp.path().join("images")),
            data_root: Some(tmp.path().join("claude")),
            agy_root: tmp.path().join("agy"),
            haa_home: tmp.path().join("haa"),
            codex_root,
            pi_root: tmp.path().join("pi"),
            reveal_path: None,
            open_path: None,
            track_connect: false,
            keep_ls_watch: false,
            lan: None,
            refresh_prices: false,
            notifier: None,
            otel_port: None,
        };
        let host = Host::start(config, Arc::new(|_| {})).expect("start Host");

        std::thread::sleep(Duration::from_secs(5));
        assert_eq!(
            host.worker_files.control().poll_ticks(),
            0,
            "idle Host must not poll codex_changes"
        );

        let start = Instant::now();
        host.shutdown();
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "Host::shutdown must join cv-worker-files promptly"
        );
    }
}
