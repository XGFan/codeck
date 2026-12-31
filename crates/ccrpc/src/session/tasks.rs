//! Background tasks: what the plugin and the transcript report, and stopping one from `/tasks`.

use super::*;

/// A PostToolUse that started a background task of the Main Line: `(id, kind)`. One started inside
/// a Subagent Run (the hook carries its `agent_id`) is that run's: its result notification goes to
/// the run, so the Main Line would never see it end.
fn launched(i: &Value) -> Option<(String, TaskKind)> {
    if !i["agent_id"].is_null() {
        return None;
    }
    let resp = &i["tool_response"];
    let text = |v: &Value| v.as_str().map(str::to_string);
    match i["tool_name"].as_str() {
        Some("Bash") => text(&resp["backgroundTaskId"]).map(|id| (id, TaskKind::Shell)),
        Some("Agent" | "Task") if resp["isAsync"] == true => {
            text(&resp["agentId"]).map(|id| (id, TaskKind::Agent))
        }
        Some("Monitor") => text(&resp["taskId"]).map(|id| (id, TaskKind::Monitor)),
        Some("Workflow") => text(&resp["taskId"]).map(|id| (id, TaskKind::Workflow)),
        _ => None,
    }
}

/// A PostToolUse of the Main Line that spawned a teammate (Agent with `name`), as a task until a
/// Stop lists it: under its `agentId` (Stop gives it another id) and with no call, like every task
/// that ends by leaving Stop's list.
fn spawned_teammate(i: &Value) -> Option<BgTask> {
    let resp = &i["tool_response"];
    if !i["agent_id"].is_null() || resp["status"] != "teammate_spawned" {
        return None;
    }
    let id = resp["agentId"].as_str()?.to_string();
    Some(BgTask {
        agent_id: Some(id.clone()),
        id,
        kind: TaskKind::Agent,
        tool_use_id: None,
        description: i["tool_input"]["description"].as_str().map(str::to_string),
        command: None,
        status: "running".into(),
        idle: false,
    })
}

/// A main-line SendMessage that resumed a background Subagent after it ended: the Subagent's id.
fn resumed(i: &Value) -> Option<String> {
    if !i["agent_id"].is_null() || i["tool_name"] != "SendMessage" {
        return None;
    }
    i["tool_response"]["resumedAgentId"]
        .as_str()
        .map(str::to_string)
}

/// The requests of background Subagents that are no longer running (stopped, finished or killed):
/// a Subagent's `agent_id` is its task's id. Its dialog is not shown until answered on the
/// screen, and a stopped one never gets a result that would end the request.
fn stopped_agents_requests(requests: &[HookRequest], tasks: &[BgTask]) -> Vec<String> {
    requests
        .iter()
        .filter(|r| {
            r.agent_id.as_deref().is_some_and(|a| {
                tasks
                    .iter()
                    .any(|t| t.id == a && t.kind == TaskKind::Agent && t.status != "running")
            })
        })
        .map(|r| r.id.clone())
        .collect()
}

/// Stop's `background_tasks` (Claude Code's running tasks) into `tasks`: running ones ccrpc did not
/// see start (`seen`: in the transcript) are added. A Monitor tool's task is listed as a `shell`
/// there; seen start (plugin or transcript), it keeps its kind. A teammate (Agent with `name`) is
/// listed as `teammate` and counts as a Subagent; the one [`spawned_teammate`] added with that
/// description takes the id it has here. It only goes idle between messages (SubagentStop each
/// time) until shut down. A `monitor` that runs a command is a plugin's (2.1.329 lists it so;
/// before, as a `shell`); Claude Code's own monitors (`monitor` without a command, e.g. an
/// artifact's live updates) are left out: `/tasks` does not show them and no notification ends
/// them.
///
/// A task known only from an earlier Stop that this one no longer lists has ended (`completed`): no
/// notification ends a teammate. Without the list (`bg` not an array) nothing ends.
fn merge_stop_tasks(tasks: &mut Vec<BgTask>, seen: impl Fn(&str) -> bool, bg: &Value) {
    let Some(bg) = bg.as_array() else { return };
    for b in bg.iter().filter(|b| b["type"] == "teammate") {
        let Some(id) = b["id"].as_str() else { continue };
        if tasks.iter().any(|t| t.id == id) {
            continue;
        }
        let spawned = tasks.iter_mut().find(|t| {
            t.status == "running"
                && t.agent_id.as_ref() == Some(&t.id)
                && t.description.as_deref() == b["description"].as_str()
        });
        if let Some(t) = spawned {
            t.id = id.to_string();
        }
    }
    for t in tasks.iter_mut() {
        if t.tool_use_id.is_none()
            && t.status == "running"
            && !bg.iter().any(|b| b["id"].as_str() == Some(t.id.as_str()))
        {
            t.status = "completed".into();
            t.idle = false;
        }
    }
    for t in bg {
        let Some(id) = t["id"].as_str() else { continue };
        if tasks.iter().any(|h| h.id == id) || seen(id) {
            continue;
        }
        let kind = match t["type"].as_str() {
            Some("subagent" | "teammate") => TaskKind::Agent,
            Some("shell") => TaskKind::Shell,
            Some("workflow") => TaskKind::Workflow,
            Some("monitor") if t["command"].as_str().is_some_and(|c| !c.trim().is_empty()) => {
                TaskKind::Monitor
            }
            _ => continue,
        };
        tasks.push(BgTask {
            id: id.to_string(),
            kind,
            tool_use_id: None,
            description: t["description"].as_str().map(str::to_string),
            command: t["command"].as_str().map(str::to_string),
            status: t["status"].as_str().unwrap_or("running").to_string(),
            idle: false,
            agent_id: None,
        });
    }
}

/// `tasks` for `now` when it differs from what was sent last (`sent`, updated).
fn changed_tasks(sent: &mut Option<Vec<BgTask>>, now: Vec<BgTask>) -> Option<Value> {
    if sent.as_ref() == Some(&now) {
        return None;
    }
    let ev = json!({"type": "tasks", "tasks": now});
    *sent = Some(now);
    Some(ev)
}

impl Engine {
    /// `tasks` once the background tasks (or their status) changed.
    pub(super) fn sync_tasks(&mut self) {
        let now = self.tasks();
        if let Some(ev) = changed_tasks(&mut self.tasks_sent, now) {
            self.emit(ev);
        }
    }

    /// Ends the requests of background Subagents whose task is no longer running (see
    /// [`stopped_agents_requests`]): `request_end` follows from the request list.
    pub(super) fn end_stopped_agent_requests(&mut self) {
        if self.requests.iter().all(|r| r.agent_id.is_none()) {
            return;
        }
        for id in stopped_agents_requests(&self.requests, &self.tasks()) {
            crate::clog!("request {id} ended: its background Subagent stopped");
            self.resolve(&id);
        }
    }

    /// A background task the plugin saw start: Bash `run_in_background`, an async Agent, a
    /// Monitor, a Workflow (from the tool's response), or a background Subagent that a SendMessage
    /// resumed after it ended (it runs until its next notification).
    pub(super) fn note_background_launch(&mut self, tool_use_id: &str, i: &Value) {
        let (resp, input) = (&i["tool_response"], &i["tool_input"]);
        let text = |v: &Value| v.as_str().map(str::to_string);
        // TaskStop ends a task without a notification of its own (a shell's never comes).
        if i["tool_name"] == "TaskStop" {
            let id = text(&input["task_id"]).or_else(|| text(&input["shell_id"]));
            if let Some(id) = id
                && self
                    .tasks()
                    .iter()
                    .any(|t| t.id == id && t.status == "running")
            {
                self.set_task_status(&id, "stopped");
            }
            return;
        }
        if let Some(id) = resumed(i) {
            self.set_task_status(&id, "running");
            return;
        }
        let task = spawned_teammate(i).or_else(|| {
            let (id, kind) = launched(i)?;
            Some(BgTask {
                id,
                kind,
                tool_use_id: Some(tool_use_id.to_string()),
                description: text(&input["description"])
                    .or_else(|| text(&resp["description"]))
                    .or_else(|| text(&resp["summary"]))
                    .or_else(|| text(&resp["workflowName"])),
                command: matches!(kind, TaskKind::Shell | TaskKind::Monitor)
                    .then(|| text(&input["command"]))
                    .flatten(),
                status: "running".into(),
                idle: false,
                agent_id: None,
            })
        });
        let Some(task) = task else { return };
        if self.hook_tasks.iter().any(|t| t.id == task.id) {
            return;
        }
        if self.hook_tasks.len() >= 256 {
            self.hook_tasks.remove(0);
        }
        self.hook_tasks.push(task);
    }

    /// SubagentStart / SubagentStop of the Subagent `id`. For a teammate they begin and end a round.
    /// Any other finished on its own (a stopped one gets no SubagentStop); the notice that follows
    /// says how.
    pub(super) fn note_subagent(&mut self, id: &str, stopped: bool) {
        if let Some(t) = self
            .hook_tasks
            .iter_mut()
            .find(|t| t.agent_id.as_deref() == Some(id))
        {
            t.idle = stopped && t.status == "running";
        } else if stopped
            && self
                .hook_tasks
                .iter()
                .any(|t| t.id == id && t.status == "running")
        {
            self.set_task_status(id, "completed");
        }
    }

    /// Stop's `background_tasks`: see [`merge_stop_tasks`].
    pub(super) fn note_running_tasks(&mut self, bg: &Value) {
        let tailer = self.tailer.as_ref();
        let seen = |id: &str| tailer.is_some_and(|tl| tl.tasks().iter().any(|h| h.id == id));
        merge_stop_tasks(&mut self.hook_tasks, seen, bg);
    }

    pub(super) fn set_task_status(&mut self, id: &str, status: &str) {
        match self.hook_tasks.iter_mut().find(|t| t.id == id) {
            Some(t) => t.status = status.to_string(),
            None => {
                // One ccrpc saw only in the transcript (started before it connected).
                if let Some(mut t) = self
                    .tailer
                    .as_ref()
                    .and_then(|tl| tl.tasks().iter().find(|t| t.id == id).cloned())
                {
                    t.status = status.to_string();
                    self.hook_tasks.push(t);
                }
            }
        }
    }

    /// Background tasks: what the plugin reported, over what the transcript recorded (tasks
    /// started before ccrpc connected).
    pub(super) fn tasks(&self) -> Vec<BgTask> {
        let mut out: Vec<BgTask> = self
            .tailer
            .as_ref()
            .map(|t| t.tasks().to_vec())
            .unwrap_or_default();
        for h in &self.hook_tasks {
            match out.iter_mut().find(|t| t.id == h.id) {
                Some(t) => {
                    t.status = h.status.clone();
                    if t.tool_use_id.is_none() {
                        t.tool_use_id = h.tool_use_id.clone();
                    }
                }
                None => out.push(h.clone()),
            }
        }
        // Known only from Stop (a plugin's monitor is listed as a shell there): its notifications
        // say it is a Monitor. A teammate is `running` between rounds too, and until the next Stop
        // after it was shut down: the Main Line tells that it is gone, and that it is idle when
        // ccrpc did not see it spawn (else its hooks did: the Main Line hears of it only once the
        // lead's turn is over).
        if let Some(tl) = self.tailer.as_ref() {
            for t in &mut out {
                if t.kind == TaskKind::Shell && tl.monitors().contains(&t.id) {
                    t.kind = TaskKind::Monitor;
                }
                if t.kind == TaskKind::Agent
                    && t.status == "running"
                    && t.tool_use_id.is_none()
                    && let Some(d) = t.description.as_deref()
                {
                    match tl.teammate_state(d) {
                        Some("exited") => {
                            t.status = "completed".into();
                            t.idle = false;
                        }
                        state if t.agent_id.is_none() => t.idle = state == Some("idle"),
                        _ => {}
                    }
                }
            }
        }
        out
    }

    /// The background tasks still running.
    pub(super) fn running_tasks(&self) -> Vec<BgTask> {
        self.tasks()
            .into_iter()
            .filter(|t| t.status == "running")
            .collect()
    }

    /// Stops a running background task from Claude Code's `/tasks` panel.
    pub(super) fn stop_task(&mut self, id: &str) -> CmdResult {
        let task = self.tasks().into_iter().find(|t| t.id == id);
        let Some(task) = task else {
            return err("unknown_request", format!("没有后台任务 {id}"));
        };
        if task.status != "running" {
            return err(
                "bad_request",
                format!("后台任务 {id} 已经结束（{}）", task.status),
            );
        }
        // The panel's list shows a shell by its command and an agent, a Monitor or a Workflow by
        // its description; a Monitor's details show its command (`Script:`), not its description.
        let needle = match task.kind {
            TaskKind::Shell => task.command.clone(),
            _ => task.description.clone(),
        }
        .unwrap_or_default();
        let detail_needle = match task.kind {
            TaskKind::Monitor => task.command.clone().unwrap_or_default(),
            _ => needle.clone(),
        };
        let detail_needle = recognize::collapse_ws(&detail_needle);
        let needle = recognize::collapse_ws(&needle);
        if needle.is_empty() {
            return err(
                "unrecognized_screen",
                format!("后台任务 {id} 没有可在面板里比对的命令或描述"),
            );
        }
        let fits = |text: &str| recognize::collapse_ws(text).contains(&needle);
        self.slash("tasks")?;
        let Some((panel, s)) = self.wait_screen(Duration::from_secs(3), |_, s| {
            recognize::tasks_panel(&s.lines)
        }) else {
            return Err(self.unrecognized("stop_task", None));
        };
        match panel {
            recognize::TasksPanel::Details(text) => {
                let fits_details = |t: &str| {
                    fits(t)
                        || (!detail_needle.is_empty()
                            && recognize::collapse_ws(t).contains(&detail_needle))
                };
                if !fits_details(&text) || !text.contains("running") {
                    self.keys(key::ESC)?;
                    return Err(self.unrecognized("stop_task", Some(&s)));
                }
            }
            recognize::TasksPanel::List(rows) => {
                match recognize::task_row(&rows, &needle) {
                    Ok(_) => {}
                    Err(why) => {
                        self.keys(key::ESC)?;
                        let id = self.next_screen_id("unrecognized");
                        self.emit_request(json!({"type": "unrecognized", "request_id": id,
                            "context": format!("stop_task：{why}"), "lines": s.lines}));
                        return err("unrecognized_screen", format!("stop_task：{why}"));
                    }
                };
                // Move one row at a time (group titles are skipped by the cursor) until the
                // cursor is on the target row.
                let mut moved = false;
                for _ in 0..=rows.len() {
                    let Some(recognize::TasksPanel::List(now)) = self
                        .screen()
                        .ok()
                        .and_then(|s| recognize::tasks_panel(&s.lines))
                    else {
                        break;
                    };
                    // Found afresh each time: a running row's timer may change between frames.
                    let (Some(cur), Ok(want)) = (
                        now.iter().position(|(_, sel)| *sel),
                        recognize::task_row(&now, &needle),
                    ) else {
                        break;
                    };
                    if cur == want {
                        moved = true;
                        break;
                    }
                    let before = self.conn.generation();
                    self.keys(if want > cur { key::DOWN } else { key::UP })?;
                    self.conn.wait_change(before, Duration::from_millis(500));
                }
                if !moved {
                    self.keys(key::ESC)?;
                    return Err(self.unrecognized("stop_task", None));
                }
            }
        }
        self.keys(b"x")?;
        // The panel shows it at once; Claude Code tells the transcript only on the next turn.
        let ended = self.wait_screen(Duration::from_secs(5), |_, s| match recognize::tasks_panel(
            &s.lines,
        ) {
            Some(recognize::TasksPanel::List(rows)) => {
                recognize::task_row(&rows, &needle).is_err().then_some(())
            }
            Some(recognize::TasksPanel::Details(t)) => (!t.contains("running")).then_some(()),
            // The panel closed: back at the input box (not replaced by some other dialog).
            None => recognize::input_text(s).map(|_| ()),
        });
        if self
            .screen()
            .ok()
            .and_then(|s| recognize::tasks_panel(&s.lines))
            .is_some()
        {
            self.keys(key::ESC)?;
        }
        if ended.is_none() {
            return err("timeout", format!("5 秒内面板上的后台任务 {id} 仍在运行"));
        }
        let tid = id.to_string();
        if let Some(t) = self.tailer.as_mut() {
            t.mark_stopped(&tid);
        }
        // Claude Code's notice (`killed`) reaches the plugin at once when the main line is idle,
        // else once the running tool ends; until then the task is `stopped`.
        let status_of = |e: &Engine| {
            e.tasks()
                .into_iter()
                .find(|t| t.id == tid)
                .map(|t| t.status)
        };
        if status_of(self).as_deref() == Some("running") {
            self.set_task_status(&tid, "stopped");
        }
        self.wait_until(Duration::from_secs(2), |e| {
            status_of(e).is_some_and(|s| s != "running" && s != "stopped")
        });
        Ok(json!({"status": status_of(self)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_go_out_only_when_they_changed() {
        let shell = BgTask {
            id: "b1".into(),
            kind: TaskKind::Shell,
            tool_use_id: Some("toolu_1".into()),
            description: None,
            command: Some("sleep 30".into()),
            status: "running".into(),
            idle: false,
            agent_id: None,
        };
        let mut sent = None;
        // The first list goes out, even an empty one (nothing was sent: after /clear).
        assert_eq!(
            changed_tasks(&mut sent, Vec::new()),
            Some(json!({"type": "tasks", "tasks": []}))
        );
        assert_eq!(changed_tasks(&mut sent, Vec::new()), None);
        let ev = changed_tasks(&mut sent, vec![shell.clone()]).unwrap();
        assert_eq!(ev["tasks"][0]["status"], "running");
        assert_eq!(changed_tasks(&mut sent, vec![shell.clone()]), None);
        let stopped = BgTask {
            status: "killed".into(),
            ..shell
        };
        let ev = changed_tasks(&mut sent, vec![stopped]).unwrap();
        assert_eq!(ev["tasks"][0]["status"], "killed");
    }

    #[test]
    fn a_stopped_background_subagent_ends_its_requests() {
        let request = |id: &str, agent: Option<&str>| HookRequest {
            id: id.into(),
            tool_name: "Bash".into(),
            input: Value::Null,
            agent_id: agent.map(str::to_string),
            at: Instant::now(),
            away_since: None,
            reply: None,
            in_tool: false,
        };
        let task = |id: &str, status: &str| BgTask {
            id: id.into(),
            kind: TaskKind::Agent,
            tool_use_id: None,
            description: None,
            command: None,
            status: status.into(),
            idle: false,
            agent_id: None,
        };
        let requests = [
            request("main", None),
            request("a1-req", Some("a1")),
            request("a2-req", Some("a2")),
            request("unknown", Some("a3")),
        ];
        let tasks = [task("a1", "stopped"), task("a2", "running")];
        // Only the stopped one's; a main-line request and an unknown agent's stay.
        assert_eq!(stopped_agents_requests(&requests, &tasks), ["a1-req"]);
        for status in ["completed", "failed", "killed"] {
            let tasks = [task("a2", status)];
            assert_eq!(stopped_agents_requests(&requests, &tasks), ["a2-req"]);
        }
    }

    #[test]
    fn a_subagent_runs_own_background_task_is_not_the_main_lines() {
        let bash = |agent: Value| {
            json!({"tool_name": "Bash", "agent_id": agent,
                "tool_response": {"backgroundTaskId": "bsaikv62p"}})
        };
        assert_eq!(
            launched(&bash(Value::Null)),
            Some(("bsaikv62p".into(), TaskKind::Shell))
        );
        assert_eq!(launched(&bash(json!("ae174d96c4d6404de"))), None);
    }

    /// A teammate counts from its spawn, not from the end of the turn that spawned it: the lead may
    /// wait for it in that very turn. Stop then lists it under another id.
    #[test]
    fn a_teammate_is_a_task_from_its_spawn() {
        let spawn = |agent: Value, id: &str, description: &str| {
            json!({"tool_name": "Agent", "agent_id": agent, "tool_input": {"description": description},
                "tool_response": {"status": "teammate_spawned", "agentId": id, "name": "rev"}})
        };
        assert_eq!(
            spawned_teammate(&spawn(json!("a1"), "arev-0", "review")),
            None
        );
        let mut tasks: Vec<_> = [("arev-1", "review a"), ("arev-2", "review b")]
            .iter()
            .filter_map(|(id, d)| spawned_teammate(&spawn(Value::Null, id, d)))
            .collect();
        let now = |tasks: &[BgTask]| -> Vec<(String, String)> {
            tasks
                .iter()
                .map(|t| (t.id.clone(), t.status.clone()))
                .collect()
        };
        let is = |id: &str, status: &str| (id.to_string(), status.to_string());
        assert_eq!(
            now(&tasks),
            [is("arev-1", "running"), is("arev-2", "running")]
        );
        // The second was shut down within the turn.
        let bg = json!([{"id": "t1", "type": "teammate", "status": "running", "description": "review a"}]);
        merge_stop_tasks(&mut tasks, |_| false, &bg);
        assert_eq!(
            now(&tasks),
            [is("t1", "running"), is("arev-2", "completed")]
        );
        // The client tells which Teammate it is by the agentId, which stays.
        assert_eq!(json!(tasks[0])["agent_id"], "arev-1");
        // Spawned again with the same description: a task of its own.
        tasks.extend(spawned_teammate(&spawn(Value::Null, "arev-3", "review b")));
        let bg = json!([
            {"id": "t1", "type": "teammate", "status": "running", "description": "review a"},
            {"id": "t3", "type": "teammate", "status": "running", "description": "review b"},
        ]);
        merge_stop_tasks(&mut tasks, |_| false, &bg);
        assert_eq!(
            now(&tasks),
            [
                is("t1", "running"),
                is("arev-2", "completed"),
                is("t3", "running")
            ]
        );
    }

    /// claude 2.1.341's response to a SendMessage that resumed a background Subagent that had ended.
    #[test]
    fn a_send_message_resumes_an_ended_subagent() {
        let send = |agent: Value, resp: Value| json!({"tool_name": "SendMessage", "agent_id": agent, "tool_response": resp});
        let resume = json!({"success": true, "message": "Resuming agent ab2beb0",
            "resumedAgentId": "ab2beb0b701a151bb", "revivedAgentId": "ab2beb0b701a151bb"});
        assert_eq!(
            resumed(&send(Value::Null, resume.clone())).as_deref(),
            Some("ab2beb0b701a151bb")
        );
        // A Subagent's own message, and one that resumed nothing, leave the main line's tasks be.
        assert_eq!(resumed(&send(json!("a1"), resume)), None);
        let queued = json!({"success": true, "message": "Message queued for the main conversation's next turn."});
        assert_eq!(resumed(&send(Value::Null, queued)), None);
    }

    #[test]
    fn stop_lists_a_teammate_as_a_subagent_until_it_is_gone() {
        let hooked = BgTask {
            id: "ae174d96c4d6404de".into(),
            kind: TaskKind::Agent,
            tool_use_id: Some("toolu_1".into()),
            description: Some("ccrpc side".into()),
            command: None,
            status: "running".into(),
            idle: false,
            agent_id: None,
        };
        let mut tasks = vec![hooked.clone()];
        let both = json!([
            {"id": "tbriefqlv", "type": "teammate", "status": "running", "description": "CoDeck side"},
            {"id": "ae174d96c4d6404de", "type": "subagent", "status": "running", "description": "ccrpc side"},
        ]);
        merge_stop_tasks(&mut tasks, |_| false, &both);
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            (
                tasks[1].id.as_str(),
                tasks[1].kind,
                tasks[1].status.as_str()
            ),
            ("tbriefqlv", TaskKind::Agent, "running")
        );
        assert_eq!(tasks[1].description.as_deref(), Some("CoDeck side"));
        // A Stop without the list (StopFailure) ends nothing.
        merge_stop_tasks(&mut tasks, |_| false, &Value::Null);
        assert_eq!(tasks[1].status, "running");
        // Shut down: the next Stop no longer lists it. One seen start keeps waiting for its notification.
        merge_stop_tasks(&mut tasks, |_| false, &json!([]));
        assert_eq!(tasks[1].status, "completed");
        assert_eq!(tasks[0], hooked);
    }

    /// claude 2.1.329 lists a plugin's monitor as `monitor` with its command (before: `shell`);
    /// Claude Code's own monitors have none and stay out.
    #[test]
    fn stop_lists_a_monitor_that_runs_a_command() {
        let mut tasks = Vec::new();
        let bg = json!([
            {"id": "b67jpgyqc", "type": "monitor", "status": "running", "description": "probe events",
                "command": "sleep 3; echo ping; sleep 300"},
            {"id": "m-own", "type": "monitor", "status": "running", "description": "artifact live updates"},
        ]);
        merge_stop_tasks(&mut tasks, |_| false, &bg);
        assert_eq!(tasks.len(), 1);
        assert_eq!(
            (
                tasks[0].id.as_str(),
                tasks[0].kind,
                tasks[0].command.as_deref()
            ),
            (
                "b67jpgyqc",
                TaskKind::Monitor,
                Some("sleep 3; echo ping; sleep 300")
            )
        );
    }
}
