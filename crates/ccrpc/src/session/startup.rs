//! `ccrpc attach` / `ccrpc new`: their options, finding the Holder, starting the Pane through
//! `toh`, and running the engine on stdin.

use super::*;
use crate::rpc::RewindOption;

fn stdin_lines(wake: Arc<Wake>) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
            wake.bump();
        }
        // stdin closed: wake the loop so it sees the disconnect.
        wake.bump();
    });
    rx
}

/// SIGTERM came: the engine ends as when stdin closes.
static TERMINATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn on_sigterm(_: libc::c_int) {
    TERMINATED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// SIGTERM was received (CoDeck's Disconnect fallback): the run loop detaches from the Holder and
/// exits once the command in progress is done, never halfway through its keys.
pub(super) fn terminated() -> bool {
    TERMINATED.load(std::sync::atomic::Ordering::SeqCst)
}

fn run_engine(e: Engine) -> Result<()> {
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe; system calls it
    // interrupts are restarted (BSD `signal` semantics on macOS).
    let handler: extern "C" fn(libc::c_int) = on_sigterm;
    unsafe { libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t) };
    let lines = stdin_lines(e.wake.clone());
    e.run(lines)
}

/// `attach <Holder ID | sessionId>`.
pub fn resolve_target(roots: &Roots, target: &str) -> Result<Pane> {
    let panes = toh::list(roots)?;
    if let Some(p) = panes.iter().find(|p| p.id == target) {
        return Ok(p.clone());
    }
    // A sessionId: find its process via the Process Files, then the Holder above it.
    std::fs::metadata(roots.sessions_dir()).context("读不到 Claude Code 的 sessions 目录")?;
    let table = locate::process_table()?;
    let files = procfile::all_with_job(roots);
    for (pf, job) in &files {
        if pf.session_id.as_deref() != Some(target) {
            continue;
        }
        let Some(pid) = pf.pid else { continue };
        // A pid reused by another process is not this Session (procStart check).
        if !procfile::is_alive(pf) {
            continue;
        }
        // A conversation moved to the background runs under the daemon: its Pane is the one
        // whose claude moved it there.
        let front = job
            .job_id
            .as_deref()
            .filter(|j| job.runs(pf, j))
            .and_then(|j| {
                files
                    .iter()
                    .find(|(p, f)| f.parked_job_id.as_deref() == Some(j) && procfile::is_alive(p))
                    .and_then(|(p, _)| p.pid)
            });
        if let Some(pane) = locate::holder_of_pid(&table, &panes, front.unwrap_or(pid)) {
            return Ok(pane.clone());
        }
        bail!("Session {target} 不在 clay 的 Holder 里运行，无法控制");
    }
    bail!("找不到 {target}：既不是运行中的 Holder，也不是运行中的 Session")
}

const ATTACH_USAGE: &str = "用法：ccrpc attach [--log FILE] <Holder ID | sessionId>";

/// The error of an ending whose reason already went out as an event (`fork` with an error,
/// `start_failed`): the process still ends with it, but no `fatal` is added.
#[derive(Debug)]
pub struct Reported(pub String);

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Reported {}

/// An error that ends `attach` or `new` is the last line of stdout (`fatal`), whether it came
/// before the engine did (arguments, no Holder, another ccrpc) or from it; `main` writes the same
/// text to stderr.
fn with_fatal(r: Result<()>) -> Result<()> {
    if let Err(e) = &r
        && e.downcast_ref::<Reported>().is_none()
    {
        let v = json!({"type": "fatal", "message": format!("{e:#}")});
        crate::clog!("out {v}");
        Out::stdout().send(&v);
    }
    r
}

pub fn cmd_attach(roots: &Roots, args: &[String]) -> Result<()> {
    with_fatal(attach(roots, args))
}

pub fn cmd_new(roots: &Roots, args: &[String]) -> Result<()> {
    with_fatal(new(roots, args))
}

fn attach(roots: &Roots, args: &[String]) -> Result<()> {
    let mut target = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--log" => crate::log::open(Path::new(it.next().context("--log 需要文件")?))?,
            t if target.is_none() && !t.starts_with('-') => target = Some(t.to_string()),
            _ => bail!(ATTACH_USAGE),
        }
    }
    let Some(target) = target else {
        bail!(ATTACH_USAGE);
    };
    let pane = resolve_target(roots, &target)?;
    let table = locate::process_table()?;
    let Some(claude) = locate::find_claude_under(&table, pane.shell_pid) else {
        bail!("Holder {} 里没有运行中的 Claude Code", pane.id);
    };
    let state = hook::state_dir();
    let checkin = hook::read_checkin(&state, claude.pid);
    let pf = procfile::read_with_job(roots, claude.pid);
    if let Some(problem) = hook::checkin_problem(
        checkin.as_ref(),
        pf.as_ref().and_then(|(p, _)| p.session_id.as_deref()),
    ) {
        bail!(problem);
    }
    // A ccrpc connected to a conversation moved to the background listens on that claude's
    // socket, and keeps holding the Pane's claude's lock.
    let job = pf.and_then(|(_, j)| j.parked_job_id);
    let in_use = |pid| hook::socket_in_use(&state, pid);
    if in_use(claude.pid)
        || hook::session_locked(&state, claude.pid)
        || matches!(locate::moved(roots, &state, job.as_deref()),
            locate::Moved::In { pf, .. } if pf.pid.is_some_and(in_use))
    {
        bail!("已有 ccrpc 连着这个 Session");
    }
    run_engine(Engine::open(roots.clone(), &pane, Out::stdout())?)
}

/// Everything prepared before `toh::new_pane` for `ccrpc new` and `ccrpc run`.
pub(super) struct PreparedLaunch {
    pub(super) toh_args: Vec<String>,
    pub(super) mcp_bridge: Option<crate::mcp::McpBridgeServer>,
    pub(super) extra_registered: Vec<String>,
    pub(super) starting_marker: Option<hook::StartingMarker>,
    pub(super) fork: Option<ForkJob>,
}

/// Validates plugin availability, starts opt-in MCP bridge / extra hooks when requested, and
/// builds the `toh new` argument vector shared by `ccrpc new` and `ccrpc run`.
pub(super) fn prepare_launch(
    roots: &Roots,
    opts: &crate::launch::LaunchOptions,
) -> Result<PreparedLaunch> {
    if let Some(log) = &opts.log {
        crate::log::open(log)?;
    }
    // The plugin must be there for the Session to be controllable (ADR-0003).
    if !opts.extra_claude_args.iter().any(|a| a == "--plugin-dir") && !crate::plugin::enabled(roots)
    {
        bail!("ccrpc 插件未启用：先运行 ccrpc plugin install");
    }
    let fork = match opts.fork.clone() {
        Some(origin) => Some(fork_job(
            roots,
            origin,
            opts.cwd.as_deref(),
            opts.fork_at.clone(),
            opts.fork_restore,
            opts.fork_title.clone(),
        )?),
        None if opts.fork_at.is_some()
            || opts.fork_restore.is_some()
            || opts.fork_title.is_some() =>
        {
            bail!("--fork-at、--fork-restore、--fork-title 要和 --fork 一起用")
        }
        None => None,
    };
    let mcp_bridge = if opts.mcp_bridge_enabled() {
        let exe = std::env::current_exe().context("找不到当前 ccrpc 可执行文件路径")?;
        let internal_tool = opts
            .output_schema
            .as_ref()
            .map(crate::structured::CompiledSchema::mcp_tool_def);
        Some(crate::mcp::McpBridgeServer::start_with_internal(
            &hook::state_dir(),
            &exe,
            opts.custom_tools.clone(),
            internal_tool,
        )?)
    } else {
        None
    };
    let mut claude_args =
        opts.build_claude_args_with_bridge(mcp_bridge.as_ref().map(|b| b.config_path()))?;
    let sub_names: Vec<String> = opts
        .subscribe_hooks
        .iter()
        .map(|s| s.event.clone())
        .collect();
    let extra_events: Vec<&str> = crate::plugin::extra_events(&sub_names);
    let extra_registered: Vec<String> = extra_events.iter().map(|s| (*s).to_string()).collect();
    if !extra_events.is_empty() {
        let exe = std::env::current_exe().context("找不到当前 ccrpc 可执行文件路径")?;
        let plugin_dir = prepare_extra_plugin_dir(&hook::state_dir(), &exe, &extra_events)?;
        claude_args.extend(["--plugin-dir".to_string(), plugin_dir.display().to_string()]);
    }
    if let Some(f) = &fork {
        claude_args.extend([
            "--resume".to_string(),
            f.origin.clone(),
            "--fork-session".to_string(),
        ]);
    }
    let mut toh_args = Vec::new();
    if let Some(d) = &opts.cwd {
        toh_args.extend(["--cwd".to_string(), d.clone()]);
    }
    // The PTY starts at the size Claude Code is laid out for; whoever shows the Pane then sets it
    // (a hidden one keeps it: nobody shows it on the Mac).
    toh_args.extend([
        "--size".to_string(),
        format!("{}x{}", opts.size.0, opts.size.1),
    ]);
    if opts.hidden {
        toh_args.extend(["--window".to_string(), "hidden".to_string()]);
    }
    toh_args.push("--".into());
    // toh runs the command in the Pane's login shell: `command` keeps the user's shell functions and
    // aliases named `claude` (wrappers that add arguments) out of it, so the arguments are exactly ours.
    toh_args.push("command".into());
    // `toh new` passes only a few variables to the Pane: carry a non-default config dir explicitly
    // so claude writes its Process File where ccrpc reads.
    // So does a non-default ccrpc state directory, for the plugin's hooks.
    let mut env = Vec::new();
    if roots.claude_config != Roots::default_claude_config() {
        env.push(format!(
            "CLAUDE_CONFIG_DIR={}",
            roots.claude_config.display()
        ));
    }
    if let Some(d) = std::env::var_os("CCRPC_STATE_DIR").filter(|v| !v.is_empty()) {
        env.push(format!("CCRPC_STATE_DIR={}", PathBuf::from(d).display()));
    }
    if !extra_registered.is_empty() {
        env.push(format!("CCRPC_EXTRA_HOOKS={}", extra_registered.join(",")));
    }
    let starting_marker = if !opts.subscribe_hooks.is_empty() {
        env.push(format!("CCRPC_WAIT_SOCKET={}", std::process::id()));
        Some(hook::StartingMarker::create(&hook::state_dir())?)
    } else {
        None
    };
    if !env.is_empty() {
        toh_args.push("env".into());
        toh_args.extend(env);
    }
    toh_args.push("claude".into());
    toh_args.extend(claude_args.iter().cloned());
    Ok(PreparedLaunch {
        toh_args,
        mcp_bridge,
        extra_registered,
        starting_marker,
        fork,
    })
}

/// Applies prepared launch state onto a newly opened [`Engine`].
pub(super) fn configure_engine(
    e: &mut Engine,
    opts: crate::launch::LaunchOptions,
    prep: PreparedLaunch,
    launch_prompt_due: bool,
) {
    e.set_initial_limits(opts.max_turns, opts.max_budget_usd);
    e.set_initial_hooks(opts.subscribe_hooks, prep.extra_registered);
    e.set_initial_output_schema(opts.output_schema);
    if let Some(bridge) = prep.mcp_bridge {
        e.set_mcp_bridge(bridge);
    }
    e.starting_marker = prep.starting_marker;
    e.made_pane = prep.fork.is_none();
    e.launch_prompt_due = launch_prompt_due && prep.fork.is_none();
    // Not those ccrpc adds itself: `plan` typed by hand is not `--permission-mode`'s.
    e.launch_args = if launch_prompt_due {
        opts.extra_claude_args
    } else {
        Vec::new()
    };
    e.fork = prep.fork;
}

fn new(roots: &Roots, args: &[String]) -> Result<()> {
    let opts = crate::launch::LaunchOptions::parse_new(args)?;
    let prep = prepare_launch(roots, &opts)?;
    let pane = toh::new_pane(roots, &prep.toh_args)?;
    let mut e = Engine::open(roots.clone(), &pane, Out::stdout())?;
    configure_engine(&mut e, opts, prep, true);
    run_engine(e)
}

/// A Session ID or entry uuid: letters, digits and `-`, not starting with `-` (it goes into
/// claude's arguments).
fn is_id(s: &str) -> bool {
    s.len() <= 64
        && s.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `new --fork`: what to make of the Session started from `origin` (its transcript must be there).
fn fork_job(
    roots: &Roots,
    origin: String,
    cwd: Option<&str>,
    at: Option<String>,
    restore: Option<RewindOption>,
    title: Option<String>,
) -> Result<ForkJob> {
    if !is_id(&origin) {
        bail!("--fork 的 sessionId 不对：{origin}");
    }
    if at.as_deref().is_some_and(|u| !is_id(u)) {
        bail!("--fork-at 的 uuid 不对");
    }
    if restore.is_some() && at.is_none() {
        bail!("--fork-restore 要和 --fork-at 一起用");
    }
    let title = match title {
        Some(t) => {
            let t = pty::sanitize(&t).trim().to_string();
            if t.is_empty() || t.contains(['\n', '\t']) {
                bail!("--fork-title 须是非空的一行");
            }
            Some(t)
        }
        None => None,
    };
    let here = std::env::current_dir().ok();
    let cwd = cwd
        .map(str::to_string)
        .or_else(|| here.map(|d| d.display().to_string()));
    let path = locate::find_transcript(roots, &origin, cwd.as_deref())
        .with_context(|| format!("找不到 Session {origin} 的 transcript"))?;
    Ok(ForkJob::new(
        origin,
        path,
        at,
        restore.unwrap_or(RewindOption::Conversation),
        title,
    ))
}

/// Generates the companion opt-in plugin for `extra_events` under `state_dir` and returns the
/// plugin directory path to pass to `claude --plugin-dir`.
fn prepare_extra_plugin_dir(
    state_dir: &Path,
    exe: &Path,
    extra_events: &[&str],
) -> Result<PathBuf> {
    let dir = state_dir
        .join("opt-in-plugins")
        .join(extra_events.join("-"));
    crate::plugin::generate_extra_hooks(&dir, exe, extra_events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_extra_plugin_dir_returns_direct_plugin_root() {
        let state = tempfile::tempdir().unwrap();
        let plugin_dir = prepare_extra_plugin_dir(
            state.path(),
            Path::new("/x/ccrpc"),
            &["Notification", "SessionEnd"],
        )
        .unwrap();
        assert!(plugin_dir.join(".claude-plugin/plugin.json").is_file());
        assert!(plugin_dir.join("hooks/hooks.json").is_file());
        assert!(
            !plugin_dir
                .parent()
                .unwrap()
                .join(".claude-plugin/plugin.json")
                .exists(),
            "--plugin-dir must point at the returned plugin directory, not its parent"
        );
    }
}
