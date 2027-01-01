//! Writing to the Pane: keys and pastes checked against the screen, the switch to [`WORK_SIZE`]
//! when the screen cannot be read, and the commands that type into the TUI.

use super::*;

impl Engine {
    pub fn screen(&self) -> Result<Screen> {
        let mut s = self.conn.screen();
        s.moved = self.parked_job.is_some();
        Ok(s)
    }

    /// The screen from a Snapshot taken now (before a key whose meaning depends on the screen).
    pub(super) fn fresh_screen(&self) -> std::result::Result<Screen, CmdErr> {
        let mut s = self
            .conn
            .resync(Duration::from_secs(3))
            .map_err(|e| ("io", format!("{e:#}")))?;
        s.moved = self.parked_job.is_some();
        Ok(s)
    }

    /// The screen could not be read at the size people's Clients set: switch the PTY to
    /// [`WORK_SIZE`] (once; it stays until someone's Client takes the size back). True when it
    /// switched, and the screen is worth reading again after [`Self::grow_settle`].
    pub(super) fn grow(&self) -> bool {
        if self.conn.size() == WORK_SIZE || self.conn.resize(WORK_SIZE.0, WORK_SIZE.1).is_err() {
            return false;
        }
        crate::clog!(
            "resize {}x{} -> {}x{}",
            self.size.0,
            self.size.1,
            WORK_SIZE.0,
            WORK_SIZE.1
        );
        self.grown_at.set(Some(Instant::now()));
        true
    }

    /// Claude Code is still redrawing after [`Self::grow`]: what is on the screen is not taken
    /// for anything yet.
    pub(super) fn growing(&self) -> bool {
        self.grown_at
            .get()
            .is_some_and(|t| t.elapsed() < GROW_SETTLE)
    }

    /// Waits (serving stdin) until the screen has been redrawn at the new size.
    pub(super) fn grow_settle(&mut self) {
        self.wait_until(GROW_SETTLE + Duration::from_secs(2), |e| {
            e.conn.size() == WORK_SIZE && !e.growing()
        });
    }

    /// Ticks (and serves stdin, see [`Self::serve_input`]) until `cond` holds or `timeout` passes.
    pub(super) fn wait_until(
        &mut self,
        timeout: Duration,
        mut cond: impl FnMut(&Engine) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let seen = self.wake.seen();
            self.tick();
            self.serve_input();
            if cond(self) {
                return true;
            }
            if self.exited || self.launch_failed || Instant::now() >= deadline {
                return false;
            }
            self.wake.wait(seen, TICK);
        }
    }

    /// [`Self::wait_until`] where the command has pressed its last key and only waits for the
    /// outcome: an `abort` arriving meanwhile runs at once instead of after the command.
    pub(super) fn wait_after_keys(
        &mut self,
        timeout: Duration,
        cond: impl FnMut(&Engine) -> bool,
    ) -> bool {
        let was = std::mem::replace(&mut self.abort_point, true);
        let ok = self.wait_until(timeout, cond);
        self.abort_point = was;
        ok
    }

    /// Polls the screen (serving stdin) until `f` returns `Some`.
    pub(super) fn wait_screen<T>(
        &mut self,
        timeout: Duration,
        mut f: impl FnMut(&Engine, &Screen) -> Option<T>,
    ) -> Option<(T, Screen)> {
        let deadline = Instant::now() + timeout;
        loop {
            let seen = self.conn.generation();
            self.tick();
            self.serve_input();
            if let Ok(s) = self.screen()
                && let Some(v) = f(self, &s)
            {
                return Some((v, s));
            }
            if self.exited || self.launch_failed || Instant::now() >= deadline {
                return None;
            }
            self.conn.wait_change(seen, TICK);
        }
    }

    pub(super) fn paste(&self, text: &str) -> std::result::Result<(), CmdErr> {
        crate::clog!(
            "paste {} chars: {:?}",
            text.chars().count(),
            text.chars().take(60).collect::<String>()
        );
        self.conn.paste(text).map_err(|e| ("io", format!("{e:#}")))
    }

    pub(super) fn keys(&self, bytes: &[u8]) -> std::result::Result<(), CmdErr> {
        crate::clog!("keys {:?}", String::from_utf8_lossy(bytes));
        let seen = self.conn.generation();
        self.conn
            .input(bytes)
            .map_err(|e| ("io", format!("{e:#}")))?;
        std::thread::sleep(KEY_MIN_GAP);
        self.conn.wait_change(seen, KEY_SETTLE - KEY_MIN_GAP);
        Ok(())
    }

    /// Every failed reading of the screen ends here (a dialog held by a draft, see
    /// [`held_by_draft`], says so instead). At a size other than [`WORK_SIZE`] the PTY
    /// switches to it, so that trying again reads the screen as Claude Code lays it out.
    pub(super) fn unrecognized(&mut self, context: &str, s: Option<&Screen>) -> CmdErr {
        let lines = match s {
            Some(s) => s.lines.clone(),
            None => self.screen().map(|s| s.lines).unwrap_or_default(),
        };
        if recognize::waits_for_draft(&lines) {
            return held_by_draft();
        }
        let id = self.next_screen_id("unrecognized");
        self.emit_request(
            json!({"type": "unrecognized", "request_id": id, "context": context, "lines": lines}),
        );
        let msg = if self.grow() {
            format!(
                "{context}：屏幕与已知布局不符，窗格已调成 {}×{}",
                WORK_SIZE.0, WORK_SIZE.1
            )
        } else {
            format!("{context}：屏幕与已知布局不符")
        };
        ("unrecognized_screen", msg)
    }

    /// Waits up to `timeout` for the prompt input box; when it does not show at the size people
    /// set, switches to [`WORK_SIZE`] and waits for it once more (no key pressed before either).
    pub(super) fn await_input_box(&mut self, timeout: Duration) {
        let seen = |_: &Engine, s: &Screen| recognize::input_text(s).map(|_| ());
        if self.wait_screen(timeout, seen).is_none() && self.grow() {
            self.grow_settle();
            self.wait_screen(Duration::from_secs(2), seen);
        }
    }

    /// The prompt input box is on screen (no dialog has it): returns its text.
    pub(super) fn input_box_now(&mut self) -> std::result::Result<String, CmdErr> {
        let s = self.screen().map_err(|e| ("io", format!("{e:#}")))?;
        if recognize::btw_panel(&s.lines).is_some() {
            return err("btw_open", "/btw 面板还开着，关闭后才能发送");
        }
        recognize::input_text(&s).ok_or_else(|| self.unrecognized("输入框", Some(&s)))
    }

    /// Empties the prompt input box (`ctrl+u` + backspace per line) and leaves shell mode (Backspace
    /// on its empty `!` box), checking the screen.
    pub(super) fn clear_input(&mut self) -> std::result::Result<(), CmdErr> {
        if self.btw_open() {
            return err("btw_open", "/btw 面板还开着，关闭后才能发送");
        }
        // Just after startup the Process File says idle before the TUI is drawn.
        self.await_input_box(Duration::from_secs(2));
        for _ in 0..4 {
            let text = self.input_box_now()?;
            if text.is_empty() {
                return Ok(());
            }
            if text == "!" {
                self.keys(key::BACKSPACE)?;
                self.wait_screen(Duration::from_millis(500), |_, s| {
                    recognize::input_text(s).filter(|t| t != "!")
                });
                continue;
            }
            let n = text.lines().count().max(1);
            let mut b = Vec::new();
            for i in 0..n {
                b.extend_from_slice(key::CTRL_U);
                if i + 1 < n {
                    b.extend_from_slice(key::BACKSPACE);
                }
            }
            self.keys(&b)?;
            self.wait_screen(Duration::from_millis(500), |_, s| {
                recognize::input_text(s).filter(|t| t.is_empty())
            });
        }
        if self.input_box_now()?.is_empty() {
            return Ok(());
        }
        if let Ok(s) = self.screen() {
            crate::clog!("input box not cleared");
            crate::log::screen(s.lines.iter().map(String::as_str));
        }
        err("input_not_empty", "输入框清不空")
    }

    /// Ensures the prompt input box is empty before typing: when `keep_draft` is set, refuses
    /// without pressing any key if anything is in the box; otherwise clears it.
    pub(super) fn prepare_input(&mut self, keep_draft: bool) -> std::result::Result<(), CmdErr> {
        if keep_draft {
            if !self.input_box_now()?.is_empty() {
                return err("has_draft", "输入框里有未发送的内容");
            }
            return Ok(());
        }
        self.clear_input()
    }

    /// Pastes `clean` and presses Enter, checking before each step that the input box (not a
    /// dialog) has the screen, so Enter cannot answer a dialog.
    pub(super) fn paste_and_submit(&mut self, clean: &str) -> std::result::Result<(), CmdErr> {
        let before = self.input_box_now()?;
        self.paste(clean)?;
        // Long pastes show as a `[Pasted text …]` placeholder: wait for the box to change.
        self.wait_screen(Duration::from_secs(2), |_, s| {
            recognize::input_text(s).filter(|t| !t.is_empty() && *t != before)
        });
        self.input_box_now()?;
        self.keys(key::ENTER)
    }

    pub(super) fn require(&self, ok: bool, code: &'static str) -> std::result::Result<(), CmdErr> {
        if self.state == State::Exited {
            return err("exited", "Session 已结束");
        }
        if ok {
            Ok(())
        } else {
            err(code, format!("当前状态为 {}", self.state.name()))
        }
    }

    pub(super) fn clean_text(text: &str) -> std::result::Result<String, CmdErr> {
        let clean = pty::sanitize(text);
        if clean.trim().is_empty() {
            return err("bad_request", "去掉控制字符后正文为空");
        }
        Ok(clean)
    }

    /// Text the TUI would take for a `!` command (pasted, a leading `!` switches the input box to
    /// shell mode): refused where only a prompt may go (a steer, a message to the model).
    pub(super) fn no_bang(text: &str) -> std::result::Result<(), CmdErr> {
        if text.starts_with('!') {
            return err("bad_request", "这里不能发 ! 命令");
        }
        Ok(())
    }

    pub(super) fn send_prompt(&mut self, text: &str) -> CmdResult {
        self.send_prompt_with(text, &[], false, &rpc::PromptOutputSchema::Inherit)
    }

    /// Image paths made absolute (Claude Code resolves a relative one against its own cwd); each
    /// must be an existing file with no control characters.
    pub(super) fn image_paths(images: &[String]) -> std::result::Result<Vec<String>, CmdErr> {
        let mut paths = Vec::new();
        for p in images {
            // Given by its content: stored now, as the command runs (or is queued).
            if let Some(stored) = rpc::stored_image(p) {
                paths.push(stored?);
                continue;
            }
            if p.chars().any(char::is_control) {
                return Err(("bad_request", format!("图片路径里有控制字符：{p:?}")));
            }
            match std::path::absolute(p) {
                Ok(abs) if abs.is_file() => paths.push(abs.display().to_string()),
                _ => return Err(("bad_request", format!("图片文件不存在：{p}"))),
            }
        }
        Ok(paths)
    }

    /// The image paths of checked `parts`, in order.
    fn part_images(parts: &[rpc::Part]) -> Vec<String> {
        parts
            .iter()
            .filter_map(|p| match p {
                rpc::Part::Image(path) => Some(path.clone()),
                rpc::Part::Text(_) => None,
            })
            .collect()
    }

    /// `input` checked as when it is sent (steer's parts are checked likewise): image
    /// paths made absolute; of `parts`, control characters left out of the text and empty text
    /// items dropped, and without any image they become one `text`. With images, the first item
    /// cannot be text starting with `!` (a `!` command) or `/` (a slash command).
    pub(super) fn checked_input(input: &rpc::Input) -> std::result::Result<rpc::Input, CmdErr> {
        use rpc::{Input, Part};
        let parts = match input {
            Input::Text { text, images } => {
                Self::clean_text(text)?;
                return Ok(Input::Text {
                    text: text.clone(),
                    images: Self::image_paths(images)?,
                });
            }
            Input::Parts(parts) => parts,
        };
        let mut out = Vec::new();
        for p in parts {
            match p {
                Part::Text(t) => {
                    let clean = pty::sanitize(t);
                    if !clean.is_empty() {
                        out.push(Part::Text(clean));
                    }
                }
                Part::Image(path) => {
                    let abs = Self::image_paths(std::slice::from_ref(path))?;
                    out.extend(abs.into_iter().map(Part::Image));
                }
            }
        }
        let has_image = out.iter().any(|p| matches!(p, Part::Image(_)));
        // What the input box starts with decides how Claude Code takes it (an image first: a
        // prompt, whatever the text after it).
        let lead: String = out
            .iter()
            .map_while(|p| match p {
                Part::Text(t) => Some(t.as_str()),
                Part::Image(_) => None,
            })
            .collect();
        let input = Input::Parts(out);
        if !has_image {
            let text = input.typed_text();
            Self::clean_text(&text)?;
            return Ok(Input::text(text));
        }
        if lead.starts_with('!') {
            return err("bad_request", "! 命令不能带图片");
        }
        // Run as a slash command, or (not a command) sent without its images (2.1.318).
        if lead.trim_start().starts_with('/') {
            return err("bad_request", "以 / 开头的提示词不能带图片");
        }
        Ok(input)
    }

    /// `prompt`: `text` after `images`, or `parts` in order.
    pub(super) fn send_input(
        &mut self,
        input: &rpc::Input,
        keep_draft: bool,
        output_schema: &rpc::PromptOutputSchema,
    ) -> CmdResult {
        match input {
            rpc::Input::Text { text, images } => {
                self.send_prompt_with(text, images, keep_draft, output_schema)
            }
            rpc::Input::Parts(_) => match Self::checked_input(input)? {
                rpc::Input::Parts(parts) => self.send_parts(&parts, keep_draft, output_schema),
                rpc::Input::Text { text, .. } => {
                    self.send_prompt_with(&text, &[], keep_draft, output_schema)
                }
            },
        }
    }

    /// Idle and no turn open. A turn that went idle without its Stop (interrupted) closes within
    /// a few seconds: wait for that.
    fn require_prompt_ready(&mut self) -> std::result::Result<(), CmdErr> {
        if self.state == State::Idle && self.turns.active() {
            self.wait_until(Duration::from_secs(6), |e| {
                !e.turns.active() || e.state != State::Idle
            });
        }
        self.require(
            self.state == State::Idle && !self.turns.active(),
            "not_idle",
        )
    }

    pub(super) fn send_prompt_with(
        &mut self,
        text: &str,
        images: &[String],
        keep_draft: bool,
        output_schema: &rpc::PromptOutputSchema,
    ) -> CmdResult {
        self.require_prompt_ready()?;
        self.guardrails.check_before_input(false)?;
        let clean = Self::clean_text(text)?;
        // A `!` command (`!` first, as in the TUI): run in its shell mode, the output going to
        // the model.
        if let Some(cmd) = clean.strip_prefix('!') {
            if matches!(output_schema, rpc::PromptOutputSchema::Set(_)) {
                return err("bad_request", "! 命令不支持 output_schema");
            }
            if !images.is_empty() {
                return err("bad_request", "! 命令不能带图片");
            }
            return self.send_bang(cmd.trim(), keep_draft);
        }
        if btw::is_btw(&clean) {
            if matches!(output_schema, rpc::PromptOutputSchema::Set(_)) {
                return err("bad_request", "/btw 不支持 output_schema");
            }
            return self.send_btw(&clean, images, keep_draft);
        }
        let paths = Self::image_paths(images)?;
        self.prepare_input(keep_draft)?;
        // Only activate/swap structured output AFTER all pre-send checks (not_idle, guardrails,
        // input validation, draft check) have succeeded.
        self.begin_structured_turn(output_schema)?;
        self.pending_images = Some(paths.clone());
        if let Err(e) = self.paste_images(&paths) {
            self.rollback_structured_turn();
            return Err(e);
        }
        let before = self.marks.seq;
        let hook_before = self.hook_seq;
        if let Err(e) = self.paste_and_submit(&clean) {
            self.rollback_structured_turn();
            return Err(e);
        }
        // A one-line `/name …` may be a command that leaves no record (a panel).
        let slash = paths.is_empty() && is_slash_command(&clean);
        let res = self.confirm_prompt(
            &Typed::plain(clean, paths.len()),
            before,
            hook_before,
            slash,
        );
        if !matches!(&res, Ok(v) if v["delivered_as"] == "prompt") {
            self.rollback_structured_turn();
        }
        res
    }

    /// Checked `parts` with images, pasted one by one, then Enter.
    fn send_parts(
        &mut self,
        parts: &[rpc::Part],
        keep_draft: bool,
        output_schema: &rpc::PromptOutputSchema,
    ) -> CmdResult {
        self.require_prompt_ready()?;
        self.guardrails.check_before_input(false)?;
        self.prepare_input(keep_draft)?;
        self.begin_structured_turn(output_schema)?;
        self.pending_images = Some(Self::part_images(parts));
        let before = self.marks.seq;
        let hook_before = self.hook_seq;
        if let Err(e) = self
            .paste_parts(parts)
            .and_then(|()| self.input_box_now().map(|_| ()))
            .and_then(|()| self.keys(key::ENTER))
        {
            self.rollback_structured_turn();
            return Err(e);
        }
        let res = self.confirm_prompt(&Typed::parts(parts), before, hook_before, false);
        if !matches!(&res, Ok(v) if v["delivered_as"] == "prompt") {
            self.rollback_structured_turn();
        }
        res
    }

    /// After Enter: waits for the transcript to record `typed` (markers after `before`, hook
    /// prompts after `hook_before`).
    /// A `slash` command that left the input box and neither left a record nor opened a turn
    /// within [`COMMAND_QUIET`] was a panel or another command that records nothing: delivered
    /// `as "command"`.
    fn confirm_prompt(
        &mut self,
        typed: &Typed,
        before: u64,
        hook_before: u64,
        slash: bool,
    ) -> CmdResult {
        let found = |e: &Engine| e.marks.typed_after(before, typed).map(str::to_string);
        // Claude Code may have started a turn just before Enter: then the prompt waits in its queue.
        let queued = |e: &Engine| e.marks.typed_enqueued_after(before, typed);
        let hook_prompt = |e: &Engine| {
            e.hook_prompts
                .iter()
                .rev()
                .find(|(seq, _, t)| *seq > hook_before && typed.hook_matches(t))
                .map(|(_, p, _)| p.clone())
        };
        let prompt_ended = |e: &Engine| hook_prompt(e).is_some_and(|p| e.turns.prompt_ended(&p));
        let blocked_before = self.blocked_prompt_seq;
        let mut left_since: Option<Instant> = None;
        let ok = self.wait_after_keys(Duration::from_secs(30), |e| {
            if e.blocked_prompt_seq > blocked_before
                || found(e).is_some()
                || queued(e).is_some()
                || e.marks.blank_enqueues_after(before).next().is_some()
                || prompt_ended(e)
            {
                return true;
            }
            if !slash || e.hook_prompts.iter().any(|(seq, ..)| *seq > hook_before) {
                return false;
            }
            e.left_the_box(typed, &mut left_since)
        });
        if !ok {
            return err("timeout", "30 秒内没在 transcript 里看到这条提示词");
        }
        if self.blocked_prompt_seq > blocked_before {
            self.clear_blocked_prompt();
            return err("hook_blocked", "UserPromptSubmit hook 拦截了这条提示词");
        }
        if found(self).is_none()
            && queued(self).is_none()
            && self.marks.blank_enqueues_after(before).next().is_none()
            && prompt_ended(self)
        {
            return Ok(json!({
                "uuid": null,
                "prompt_id": hook_prompt(self),
                "delivered_as": "prompt"
            }));
        }
        if slash
            && found(self).is_none()
            && queued(self).is_none()
            && self.marks.blank_enqueues_after(before).next().is_none()
        {
            crate::clog!("command left no record");
            return Ok(json!({"uuid": null, "prompt_id": null, "delivered_as": "command"}));
        }
        if found(self).is_none() && queued(self).is_none() {
            // A blank enqueue may be another session's message: it is this prompt only when no
            // user entry follows at once and the text has left the input box.
            self.wait_after_keys(Duration::from_secs(2), |e| {
                found(e).is_some() || queued(e).is_some()
            });
            let still_typed = self
                .screen()
                .ok()
                .and_then(|s| recognize::input_text(&s))
                .is_some_and(|t| t.contains(&typed.needle));
            if found(self).is_none() && queued(self).is_none() && still_typed {
                return err("timeout", "回车后提示词还在输入框里");
            }
        }
        if found(self).is_none() {
            crate::clog!("prompt went into Claude Code's queue");
            // A command may leave no record while another's message comes in: not claimed.
            let queue_id = queued(self)
                .or_else(|| (!slash).then(|| self.claim_blank_enqueue(before, typed))?)
                .map(|id| format!("q{id}"));
            return Ok(
                json!({"uuid": null, "prompt_id": null, "delivered_as": "queued",
                "queue_id": queue_id}),
            );
        }
        // The plugin saw it submitted, normally before it reached the transcript.
        if hook_prompt(self).is_none() {
            self.wait_after_keys(Duration::from_secs(1), |e| hook_prompt(e).is_some());
        }
        let prompt_id = hook_prompt(self);
        Ok(json!({"uuid": found(self), "prompt_id": prompt_id, "delivered_as": "prompt"}))
    }

    /// After a blocking `UserPromptSubmit` hook blocks a prompt, Claude Code puts the rejected
    /// text back into the input box and returns to idle. Wait for the box to settle and clear
    /// that restored draft so subsequent commands do not concatenate onto it. Added to a draft
    /// typed by hand, both stay.
    fn clear_blocked_prompt(&mut self) {
        let mut idle_since: Option<Instant> = None;
        self.wait_screen(Duration::from_secs(2), |e, s| {
            let has_text = recognize::input_text(s).is_some_and(|t| !t.is_empty());
            if e.state == State::Idle {
                if has_text {
                    return Some(());
                }
                if idle_since.get_or_insert_with(Instant::now).elapsed()
                    >= Duration::from_millis(600)
                {
                    return Some(());
                }
            } else {
                idle_since = None;
            }
            None
        });
        if !self.blocked_over_draft
            && self
                .screen()
                .ok()
                .and_then(|s| recognize::input_text(&s))
                .is_some_and(|t| !t.is_empty())
        {
            let _ = self.clear_input();
        }
    }

    /// Whether `typed` has been out of the input box for [`COMMAND_QUIET`], polled with the time
    /// it was first seen gone.
    fn left_the_box(&self, typed: &Typed, since: &mut Option<Instant>) -> bool {
        let in_box = self
            .screen()
            .ok()
            .and_then(|s| recognize::input_text(&s))
            .is_some_and(|t| t.contains(&typed.needle));
        if in_box {
            *since = None;
        } else {
            since.get_or_insert_with(Instant::now);
        }
        since.is_some_and(|t| t.elapsed() >= COMMAND_QUIET)
    }

    /// The prompt went into Claude Code's queue as an enqueue without its text (submitted just as
    /// a turn started, claude keeps its text out of the record until its hooks have seen it):
    /// when that is the only such enqueue since Enter and it still waits, it is what was typed,
    /// and shows with that text. Its queue id.
    fn claim_blank_enqueue(&mut self, before: u64, typed: &Typed) -> Option<u64> {
        let blank: Vec<u64> = self.marks.blank_enqueues_after(before).collect();
        let [id] = blank[..] else {
            return None;
        };
        let t = self.tailer.as_mut()?;
        if !t.claim_queued(id, &typed.queued) {
            return None;
        }
        let items = t.queue().to_vec();
        self.note_queue_images(id, &typed.queued);
        self.set_queue(&items);
        Some(id)
    }

    /// Runs `! cmd` as the TUI does: pasted, the leading `!` switches the input box to shell mode;
    /// checked there, then Enter. Done once the transcript has its `<bash-input>` record (no
    /// UserPromptSubmit comes, so no prompt id).
    fn send_bang(&mut self, cmd: &str, keep_draft: bool) -> CmdResult {
        if cmd.is_empty() || cmd.contains('\n') {
            return err("bad_request", "! 命令必须是非空的一行");
        }
        self.prepare_input(keep_draft)?;
        let before = self.marks.seq;
        self.paste(&format!("!{cmd}"))?;
        // In shell mode, holding just this command (a long one may wrap: whitespace aside).
        let bare = |t: &str| t.split_whitespace().collect::<String>();
        let want = bare(cmd);
        let shown = self.wait_screen(Duration::from_secs(2), |_, s| {
            recognize::shell_input(s).filter(|c| bare(c) == want)
        });
        // Claude Code may have started a turn meanwhile (a task notification): Enter would queue.
        let still_idle = self.state == State::Idle && !self.turns.active();
        if shown.is_none() || !still_idle {
            let _ = self.clear_input();
            return match shown {
                None => Err(self.unrecognized("! 命令的输入框", None)),
                Some(_) => err("not_idle", "Claude Code 刚开始了一轮，! 命令没有发出"),
            };
        }
        let out = self.turns.bang_sent();
        self.apply_turns(out);
        self.keys(key::ENTER)?;
        // Its `<bash-input>` is written as it starts; failing that, the command has left the box.
        let line = format!("! {cmd}");
        let seen = |e: &Engine| e.marks.prompt_after(before, &line).map(str::to_string);
        let left = |e: &Engine| {
            e.screen()
                .ok()
                .and_then(|s| recognize::input_text(&s))
                .is_some_and(|t| t.is_empty())
        };
        self.wait_after_keys(Duration::from_secs(10), |e| seen(e).is_some());
        if let Some(uuid) = seen(self) {
            return Ok(json!({"uuid": uuid, "prompt_id": null, "delivered_as": "prompt"}));
        }
        if left(self) {
            crate::clog!("! command left the box, not in the transcript yet");
            return Ok(json!({"uuid": null, "prompt_id": null, "delivered_as": "prompt"}));
        }
        // Not run: it must not wait in the box for someone's Enter.
        let _ = self.clear_input();
        err("timeout", "回车后 ! 命令还在输入框里")
    }

    /// Images are pasted by path, as a terminal drop would; each shows as `[Image #n]`.
    pub(super) fn paste_images(&mut self, paths: &[String]) -> std::result::Result<(), CmdErr> {
        for p in paths {
            let had = recognize::image_placeholders(&self.input_box_now()?);
            self.paste(p)?;
            // One more `[Image #n]` placeholder, and the path itself is gone from the box.
            let shown = self.wait_screen(Duration::from_secs(3), |_, s| {
                recognize::input_text(s).filter(|t| {
                    !t.contains(p.as_str()) && recognize::image_placeholders(t) == had + 1
                })
            });
            if shown.is_none() {
                return Err(("bad_request", format!("Claude Code 没有把 {p} 当成图片")));
            }
        }
        Ok(())
    }

    /// Pastes checked `parts` one by one, each once the input box shows it: Claude Code resolves
    /// a pasted image path asynchronously, so pastes written back to back put the images last.
    /// Each `[Image #n]` lands at the cursor, with no space around it.
    /// On failure the box is emptied again: what was pasted must not wait there for someone's
    /// Enter.
    fn paste_parts(&mut self, parts: &[rpc::Part]) -> std::result::Result<(), CmdErr> {
        let r = self.paste_parts_in_order(parts);
        if r.is_err() {
            let _ = self.clear_input();
        }
        r
    }

    fn paste_parts_in_order(&mut self, parts: &[rpc::Part]) -> std::result::Result<(), CmdErr> {
        for p in parts {
            match p {
                rpc::Part::Image(path) => self.paste_images(std::slice::from_ref(path))?,
                rpc::Part::Text(t) => {
                    let had = self.input_box_now()?;
                    self.paste(t)?;
                    // Long text shows as a `[Pasted text …]` placeholder; trailing whitespace may
                    // not show at all.
                    let blank = t.trim().is_empty();
                    let wait = Duration::from_millis(if blank { 300 } else { 2000 });
                    let shown = self.wait_screen(wait, |_, s| {
                        recognize::input_text(s).filter(|now| *now != had)
                    });
                    if shown.is_none() && !blank {
                        return err("timeout", "粘贴的文字没出现在输入框里");
                    }
                }
            }
        }
        Ok(())
    }

    /// `prompt`: sent now when idle; with `if_busy`, while busy it goes as a steer (waiting: a
    /// dialog covers the input box, so `not_idle`), decided as it runs (no race between reading
    /// the state and choosing the command).
    pub(super) fn prompt_cmd(
        &mut self,
        input: &rpc::Input,
        if_busy: Option<rpc::IfBusy>,
        keep_draft: bool,
        output_schema: &rpc::PromptOutputSchema,
    ) -> CmdResult {
        match (if_busy, &self.state) {
            (Some(rpc::IfBusy::Steer), State::Busy) => self.steer_input(input),
            (Some(rpc::IfBusy::Steer), State::Waiting { .. }) => err("not_idle", "有请求在等作答"),
            _ => self.send_input(input, keep_draft, output_schema),
        }
    }

    /// `steer`: `text` after `images`, or `parts` in order.
    pub(super) fn steer_input(&mut self, input: &rpc::Input) -> CmdResult {
        match input {
            rpc::Input::Text { text, images } => self.steer(text, images),
            rpc::Input::Parts(_) => {
                self.require(matches!(self.state, State::Busy), "not_busy")?;
                self.guardrails.check_before_input(self.turns.active())?;
                match Self::checked_input(input)? {
                    rpc::Input::Parts(parts) => {
                        self.pending_images = Some(Self::part_images(&parts));
                        self.clear_input()?;
                        let before = self.marks.seq;
                        self.paste_parts(&parts)?;
                        self.input_box_now()?;
                        self.keys(key::ENTER)?;
                        self.confirm_steer(&Typed::parts(&parts), before, false)
                    }
                    rpc::Input::Text { text, .. } => self.steer(&text, &[]),
                }
            }
        }
    }

    pub(super) fn steer(&mut self, text: &str, images: &[String]) -> CmdResult {
        self.require(matches!(self.state, State::Busy), "not_busy")?;
        self.guardrails.check_before_input(self.turns.active())?;
        let clean = Self::clean_text(text)?;
        Self::no_bang(&clean)?;
        if btw::is_btw(&clean) {
            return self.send_btw(&clean, images, false);
        }
        let paths = Self::image_paths(images)?;
        self.pending_images = Some(paths.clone());
        self.clear_input()?;
        self.paste_images(&paths)?;
        let before = self.marks.seq;
        self.paste_and_submit(&clean)?;
        let slash = paths.is_empty() && is_slash_command(&clean);
        self.confirm_steer(&Typed::plain(clean, paths.len()), before, slash)
    }

    /// After Enter: waits for the transcript to enqueue `typed` (or record it as a prompt, the
    /// turn having just ended). A `slash` command run at once (`/goal`, a plugin's, a panel) is
    /// enqueued without its text, or not at all: delivered `as "command"` once it has left the
    /// input box and no record of it came, as in [`Self::confirm_prompt`].
    fn confirm_steer(&mut self, typed: &Typed, before: u64, slash: bool) -> CmdResult {
        let mut how = None;
        let mut queue_id = None;
        let mut left_since = None;
        self.wait_after_keys(Duration::from_secs(10), |e| {
            if let Some(id) = e.marks.typed_enqueued_after(before, typed) {
                how = Some("queued");
                queue_id = Some(format!("q{id}"));
            } else if e.marks.typed_after(before, typed).is_some() {
                how = Some("prompt");
            } else if slash && e.left_the_box(typed, &mut left_since) {
                how = Some("command");
            }
            how.is_some()
        });
        match how {
            Some("queued") => Ok(json!({"delivered_as": "queued", "queue_id": queue_id})),
            Some(h) => Ok(json!({"delivered_as": h})),
            None => err("timeout", "10 秒内没在 transcript 里看到这条插话"),
        }
    }

    pub(super) fn abort(&mut self) -> CmdResult {
        self.abort_within(Duration::from_secs(10))
    }

    fn abort_within(&mut self, timeout: Duration) -> CmdResult {
        // Esc goes to the panel while it is open, as in the terminal: the turn keeps running.
        if self.btw_open() {
            return self.close_btw();
        }
        self.require(
            matches!(self.state, State::Busy | State::Waiting { .. }),
            "not_busy",
        )?;
        // What waits in Claude Code's queue runs as the next turn right after the interrupted one,
        // as with `send_now`: the Session stays busy, the turn it was sent for is over.
        // A panel opened over it (`/status`) takes the Esc instead, and the turn goes on: no input
        // box then.
        let queued = self.state == State::Busy
            && !self.queue.is_empty()
            && recognize::input_text(&self.fresh_screen()?).is_some();
        self.keys(key::ESC)?;
        if queued {
            let out = self.turns.abort_into_queue();
            self.apply_turns(out);
        }
        if self.wait_until(timeout, |e| {
            !matches!(e.state, State::Busy | State::Waiting { .. })
                || (queued && e.queue.is_empty())
        }) {
            Ok(json!({"state": self.state.name()}))
        } else {
            err("timeout", format!("{} 秒内没有停下", timeout.as_secs()))
        }
    }

    /// Aborts the running turn once the budget is reached, and that of a prompt among claude's
    /// arguments when a limit already was before it (`--resume`). Called between commands until it stopped:
    /// the first Esc may close a panel, or start what was queued as the next turn.
    pub(super) fn enforce_budget(&mut self) {
        let working = match &self.state {
            State::Busy => true,
            // A panel over an idle Session (over a turn it stays busy): the Esc would close it.
            State::Waiting { waiting_for, .. } => waiting_for != "dialog open",
            _ => false,
        };
        if self.exited || self.launch_failed || !working || !self.turns.running() {
            return;
        }
        let refused = self.launch_turn && self.guardrails.check_before_input(false).is_err();
        if self.guardrails.budget_reached().is_none() && !refused {
            return;
        }
        crate::clog!("abort: limit reached");
        if self.launch_turn {
            self.turns.confirm();
        }
        if let Err((code, msg)) = self.abort_within(Duration::from_secs(3)) {
            crate::clog!("abort failed ({code}): {msg}");
        }
    }

    /// Sends what waits in Claude Code's queue now, as `ctrl+enter` in the TUI: the running turn is
    /// interrupted and the queue runs as the next prompt.
    pub(super) fn send_now(&mut self) -> CmdResult {
        self.require(self.state == State::Busy, "not_busy")?;
        if self.queue.is_empty() {
            return err("bad_request", "队列里没有要发的内容");
        }
        if self.has_pending_blocking_hook("Stop") {
            return err(
                "unsupported",
                "有挂起的 Stop hook，请先通过 answer_hook 处理",
            );
        }
        self.keys(key::CTRL_ENTER)?;
        let out = self.turns.send_now();
        self.apply_turns(out);
        if self.wait_after_keys(Duration::from_secs(5), |e| e.queue.is_empty()) {
            Ok(json!({}))
        } else {
            err("timeout", "5 秒内队列里的内容没有发出")
        }
    }

    /// Takes what waits in Claude Code's queue back for editing, as `↑` on the empty input box in
    /// the TUI: what can be edited there leaves the queue (a `popAll` record each) for the input
    /// box, which is then emptied; the items are returned, oldest first.
    pub(super) fn edit_queue(&mut self) -> CmdResult {
        self.require(self.state == State::Busy, "not_busy")?;
        if !self.queue.iter().any(|q| q.editable) {
            return err("bad_request", "队列里没有可取回的消息");
        }
        let items = self.take_back_queue()?;
        Ok(json!({"items": items}))
    }

    /// `↑`: everything editable leaves the queue, the input box is emptied again. The items,
    /// oldest first; `delivered` when the queue went out meanwhile.
    fn take_back_queue(&mut self) -> std::result::Result<Vec<QueueItem>, CmdErr> {
        // What the items said before they left the queue (their images are forgotten then).
        let waiting = self.queue.clone();
        // `↑` joins what it takes back with what is in the box, which keeps `!` commands queued.
        self.clear_input()?;
        let before = self.marks.seq;
        self.input_box_now()?;
        self.keys(key::UP)?;
        // One record per item, written together: done once none that can be edited is left, or
        // a moment after the last one (what Claude Code keeps queued, e.g. a `!` command among
        // others, stays); with none taken back, once the queue went out meanwhile.
        let (mut seen, mut at) = (0, Instant::now());
        self.wait_until(Duration::from_secs(5), |e| {
            let n = e.marks.popped_after(before).len();
            if n != seen {
                (seen, at) = (n, Instant::now());
            }
            !e.queue.iter().any(|q| q.editable) || (n > 0 && at.elapsed() >= POP_SETTLE)
        });
        let items = self.marks.popped_after(before);
        // The box has them now (or, had the queue just gone out, the last prompt from history).
        let cleared = self.clear_input();
        if items.is_empty() {
            cleared?;
            if !self.queue.iter().any(|q| q.editable) {
                return err("delivered", "排队的消息已经送出");
            }
            return err("timeout", "5 秒内队列里的消息没有取回");
        }
        if let Err((_, m)) = &cleared {
            crate::clog!("input box keeps what was taken back: {m}");
        }
        let items: Vec<QueueItem> = items
            .into_iter()
            .map(|(id, text)| {
                let id = format!("q{id}");
                waiting
                    .iter()
                    .find(|q| q.id == id)
                    .cloned()
                    .unwrap_or_else(|| {
                        let mut q = tail::queue_item(0, &text);
                        q.id = id;
                        q
                    })
            })
            .collect();
        Ok(items)
    }

    /// `cancel_queue`: takes the item `id` out of Claude Code's queue. The TUI only has `↑` for
    /// all that can be edited, so everything is taken back and the others are sent again as
    /// steers, in their order (as prompts if the turn ends meanwhile). Everything that can fail
    /// is checked before the first key.
    pub(super) fn cancel_queue(&mut self, id: &str) -> CmdResult {
        self.require(self.state == State::Busy, "not_busy")?;
        let Some(target) = self.queue.iter().find(|q| q.id == id) else {
            return err("not_found", format!("队列里没有 {id}"));
        };
        if !target.editable {
            return err("bad_request", format!("{id} 不能撤回"));
        }
        let mut again = Vec::new();
        for q in self.queue.iter().filter(|q| q.editable && q.id != id) {
            let Some(input) = queue_input(&q.text, q.images.as_deref()) else {
                return err(
                    "unsupported",
                    "队列里有终端里带图片输入的消息，ccrpc 放不回去",
                );
            };
            again.push((q.id.clone(), input));
        }
        if !again.is_empty() {
            self.guardrails.check_before_input(self.turns.active())?;
        }
        let taken = self.take_back_queue()?;
        // `↑` may take back more than `queue` lets edit (one enqueued without its text): all it
        // took goes back in, in its order.
        let again: Vec<(String, rpc::Input)> = taken
            .iter()
            .filter(|q| q.id != id)
            .filter_map(|q| {
                let checked = again
                    .iter()
                    .find(|(a, _)| *a == q.id)
                    .map(|(_, i)| i.clone());
                let input = checked.or_else(|| queue_input(&q.text, q.images.as_deref()));
                if input.is_none() {
                    crate::clog!("cancel_queue: {} cannot go back in", q.id);
                }
                Some((q.id.clone(), input?))
            })
            .collect();
        let Some(removed) = taken.iter().find(|q| q.id == id).cloned() else {
            // The target went out while the others were taken back: those go back in.
            let _ = self.requeue(&again);
            return err("delivered", "排队的消息已经送出");
        };
        let requeued = self.requeue(&again)?;
        Ok(json!({"removed": removed, "requeued": requeued}))
    }

    /// Sends `items` again in order, as steers while the turn runs, else as prompts. The queue ids
    /// of those that were queued.
    fn requeue(
        &mut self,
        items: &[(String, rpc::Input)],
    ) -> std::result::Result<Vec<String>, CmdErr> {
        let mut ids = Vec::new();
        for (id, input) in items {
            // Only what `↑` really took back goes in again.
            if self
                .marks
                .popped
                .iter()
                .all(|(_, n, _)| format!("q{n}") != *id)
            {
                continue;
            }
            let sent = if self.state == State::Busy {
                self.steer_input(input)
            } else {
                self.send_input(input, false, &rpc::PromptOutputSchema::Inherit)
            };
            let sent = sent.map_err(|(code, msg)| (code, format!("{msg}（{id} 没有放回）")))?;
            if let Some(q) = sent["queue_id"].as_str() {
                ids.push(q.to_string());
            }
        }
        Ok(ids)
    }

    pub(super) fn slash(&mut self, command: &str) -> CmdResult {
        self.require(self.state == State::Idle, "not_idle")?;
        let clean = Self::clean_text(command)?;
        if clean.contains(['\n', '\t']) {
            return err("bad_request", "斜杠命令必须是单行");
        }
        self.clear_input()?;
        let typed = format!("/{}", clean.trim());
        self.keys(typed.as_bytes())?;
        self.wait_screen(Duration::from_secs(1), |_, s| {
            recognize::input_text(s).filter(|t| t.starts_with(&typed))
        });
        self.input_box_now()?;
        self.keys(key::ENTER)?;
        // Submitted once the command left the input box (or a picker replaced the box).
        self.wait_screen(Duration::from_secs(2), |_, s| {
            match recognize::input_text(s) {
                Some(t) if t.starts_with(&typed) => None,
                _ => Some(()),
            }
        });
        Ok(json!({}))
    }

    /// `compact`: `/compact [instructions]`, done once the transcript records the compact boundary;
    /// fails when the Session went idle without one for [`COMPACT_IDLE`] (it failed, or was
    /// aborted). An `abort` may run meanwhile.
    pub(super) fn compact(&mut self, instructions: Option<&str>) -> CmdResult {
        let before = self.compactions;
        match instructions {
            Some(i) => self.slash(&format!("compact {i}"))?,
            None => self.slash("compact")?,
        };
        let mut idle_since: Option<Instant> = None;
        let done = self.wait_after_keys(COMPACT_TIMEOUT, |e| {
            if e.compactions > before {
                return true;
            }
            match e.state {
                State::Idle => {
                    idle_since.get_or_insert_with(Instant::now).elapsed() >= COMPACT_IDLE
                }
                _ => {
                    idle_since = None;
                    false
                }
            }
        });
        if self.compactions > before {
            return Ok(self.compacted.clone().unwrap_or_else(|| json!({})));
        }
        if done {
            return err("compact_failed", "压缩没有完成（Session 已回到 idle）");
        }
        err("timeout", "10 分钟内压缩没有完成")
    }

    /// `rename`: `/rename <title>`, done once the transcript has the title.
    pub(super) fn rename(&mut self, title: &str) -> CmdResult {
        let clean = Self::clean_text(title)?;
        let want = clean.trim().to_string();
        self.slash(&format!("rename {want}"))?;
        if !self.wait_until(Duration::from_secs(5), |e| {
            e.title.as_deref() == Some(want.as_str())
        }) {
            return err("timeout", "5 秒内没在 transcript 里看到新标题");
        }
        Ok(json!({"title": want}))
    }

    pub(super) fn send_keys(&mut self, keys: &[rpc::Key]) -> CmdResult {
        self.require(true, "")?;
        for k in keys {
            self.keys(&rpc::key_to_bytes(k))?;
        }
        Ok(json!({}))
    }

    pub(super) fn mode_now(&self) -> Option<rpc::PermissionMode> {
        self.screen()
            .ok()
            .and_then(|s| recognize::permission_mode(&s.lines))
    }

    /// Cycles the permission mode with shift+tab until the footer shows `mode`.
    pub(super) fn set_mode(&mut self, mode: rpc::PermissionMode) -> CmdResult {
        // Idle only: on the way the cycle may pass through auto (or bypass) mode.
        self.require(self.state == State::Idle, "not_idle")?;
        self.input_box_now()?;
        let Some(start) = self.mode_now() else {
            return Err(self.unrecognized("set_mode", None));
        };
        let mut cur = start;
        for _ in 0..=rpc::PermissionMode::CYCLE.len() {
            if cur == mode {
                return Ok(json!({"mode": mode.name()}));
            }
            self.keys(key::SHIFT_TAB)?;
            let was = cur;
            let next = self.wait_screen(Duration::from_secs(2), |_, s| {
                recognize::permission_mode(&s.lines).filter(|m| *m != was)
            });
            let Some((m, _)) = next else {
                let now = self.mode_now().map_or("未知", |m| m.name());
                self.unrecognized("set_mode", None);
                return err(
                    "unrecognized_screen",
                    format!("set_mode：模式行没有变化，当前为 {now}"),
                );
            };
            cur = m;
            // Never stop on bypass permissions: it is passed through, not a target.
            if cur == start {
                break;
            }
        }
        if cur == rpc::PermissionMode::Bypass {
            self.unrecognized("set_mode", None);
            return err(
                "unrecognized_screen",
                "set_mode：停在了 bypass permissions，当前为 bypass",
            );
        }
        if cur == mode {
            return Ok(json!({"mode": mode.name()}));
        }
        err("not_offered", format!("权限模式里没有 {}", mode.name()))
    }

    /// `/exit`, then wait for claude to be gone; `close_pane` also ends the Pane's shell.
    pub(super) fn exit(&mut self, close_pane: bool, stop_tasks: bool) -> CmdResult {
        self.exiting = true;
        let r = self.exit_claude(close_pane, stop_tasks);
        // The dismissed question leaves the Process File later than the screen.
        self.exit_dismissed_at =
            matches!(&r, Err((code, _)) if *code == "tasks_running").then(Instant::now);
        self.exiting = false;
        r
    }

    fn exit_claude(&mut self, close_pane: bool, stop_tasks: bool) -> CmdResult {
        self.require(self.state == State::Idle, "not_idle")?;
        let Some(pid) = self.claude_pid else {
            return err("not_idle", "还没找到 claude 进程");
        };
        self.slash("exit")?;
        // Background tasks still running make Claude Code ask first: answered only when the
        // question is the known one (`Some(cursor on "Exit and stop tasks")`).
        let asked = self.wait_screen(Duration::from_secs(10), |_, s| {
            if !transcript::live::pid_exists(pid) {
                return Some(None);
            }
            recognize::exit_with_tasks(&s.lines).map(Some)
        });
        match asked {
            Some((Some(_), _)) if !stop_tasks => {
                self.keys(key::ESC)?;
                return err(
                    "tasks_running",
                    "还有后台任务在运行：加 stop_tasks 退出并停掉它们",
                );
            }
            Some((Some(true), _)) => self.keys(key::ENTER)?,
            Some((Some(false), s)) => return Err(self.unrecognized("exit", Some(&s))),
            Some((None, _)) => {}
            // Neither gone nor asking what is known: a screen other than the input box is an
            // unknown question (no key); at the input box claude may just be slow to exit.
            None => {
                let s = self.screen().map_err(|e| ("io", format!("{e:#}")))?;
                if transcript::live::pid_exists(pid) && recognize::input_text(&s).is_none() {
                    return Err(self.unrecognized("exit", Some(&s)));
                }
            }
        }
        if !self.wait_until(Duration::from_secs(15), |_| {
            !transcript::live::pid_exists(pid)
        }) {
            return err("timeout", "15 秒内 claude 没有退出");
        }
        self.set_exited();
        if close_pane {
            // The Pane is a login shell that ran claude; ending it ends the Pane.
            self.keys(&[b"exit".as_slice(), key::ENTER].concat())?;
        }
        Ok(json!({}))
    }
}

/// What a queued item's text and images (as `queue` says them) send again: the text split at its
/// `[Image #n]` tags into `parts`. None when the images are not known, or do not fit the tags.
fn queue_input(text: &str, images: Option<&[String]>) -> Option<rpc::Input> {
    let images = images?;
    if images.is_empty() {
        return Some(rpc::Input::text(text));
    }
    let mut parts = Vec::new();
    let mut rest = text;
    let mut paths = images.iter();
    while let Some(at) = rest.find("[Image #") {
        let tail = &rest[at + "[Image #".len()..];
        let digits = tail.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || !tail[digits..].starts_with(']') {
            return None;
        }
        parts.push(rpc::Part::Text(rest[..at].to_string()));
        parts.push(rpc::Part::Image(paths.next()?.clone()));
        rest = &tail[digits + 1..];
    }
    parts.push(rpc::Part::Text(rest.to_string()));
    paths.next().is_none().then_some(rpc::Input::Parts(parts))
}

/// A single line starting with `/name`: a slash command.
fn is_slash_command(text: &str) -> bool {
    !text.contains('\n')
        && text
            .strip_prefix('/')
            .is_some_and(|r| r.starts_with(|c: char| !c.is_whitespace()))
}

/// 2.1.339 holds a permission dialog or question until the input box's draft is sent or cleared:
/// a key would land in the draft, so none is pressed.
pub(super) fn held_by_draft() -> CmdErr {
    (
        "input_not_empty",
        "输入框里有未发送的文字，claude 要等它发出或清空才接受作答".into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slash_commands_are_single_lines_starting_with_a_name() {
        assert!(is_slash_command("/cost"));
        assert!(is_slash_command("/rename new name"));
        assert!(!is_slash_command("/ x"));
        assert!(!is_slash_command("/cost\nmore"));
        assert!(!is_slash_command("look /cost"));
    }

    #[test]
    fn a_queued_item_is_sent_again_with_its_images_in_place() {
        use rpc::{Input, Part};
        let imgs = |v: &[&str]| Some(v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            queue_input("plain", imgs(&[]).as_deref()),
            Some(Input::text("plain"))
        );
        assert_eq!(
            queue_input("see [Image #2] now", imgs(&["/a.png"]).as_deref()),
            Some(Input::Parts(vec![
                Part::Text("see ".into()),
                Part::Image("/a.png".into()),
                Part::Text(" now".into()),
            ]))
        );
        // Images the caller does not know, or that do not fit the tags.
        assert_eq!(queue_input("[Image #1]", None), None);
        assert_eq!(
            queue_input("[Image #1] [Image #2]", imgs(&["/a.png"]).as_deref()),
            None
        );
        assert_eq!(
            queue_input("[Image #1]", imgs(&["/a.png", "/b.png"]).as_deref()),
            None
        );
    }

    use rpc::{Input, Part};

    #[test]
    fn parts_are_checked_up_front() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("a.png");
        std::fs::write(&img, b"png").unwrap();
        let img = img.display().to_string();
        let check = |parts: Vec<Part>| Engine::checked_input(&Input::Parts(parts));
        let text = |t: &str| Part::Text(t.into());
        // Empty text items dropped, control characters left out; every image path checked.
        assert_eq!(
            check(vec![
                text("a\x07 "),
                Part::Image(img.clone()),
                text(""),
                text(" b")
            ]),
            Ok(Input::Parts(vec![
                text("a "),
                Part::Image(img.clone()),
                text(" b")
            ]))
        );
        let missing = dir.path().join("none.png").display().to_string();
        let e = check(vec![text("a"), Part::Image(missing)]).unwrap_err();
        assert_eq!(e.0, "bad_request");
        assert_eq!(check(vec![Part::Image(img.clone())]).map(|_| ()), Ok(()));
        // Without images: one text, which must not be empty.
        assert_eq!(
            check(vec![text("a "), text(""), text("b")]),
            Ok(Input::text("a b"))
        );
        assert_eq!(
            check(vec![text(" "), text("\x07")]).unwrap_err().0,
            "bad_request"
        );
        // A `!` command cannot go with images (without, it runs as one).
        assert_eq!(
            check(vec![text("!"), text("ls"), Part::Image(img.clone())])
                .unwrap_err()
                .0,
            "bad_request"
        );
        // Only text at the very start counts: after an image the box is a prompt.
        let after_image = vec![Part::Image(img.clone()), text("!!! 为什么"), text(" /tmp")];
        assert_eq!(check(after_image.clone()), Ok(Input::Parts(after_image)));
        // `/` first with images: a slash command, or a prompt Claude Code sends without them.
        for first in ["/review 看这个截图 ", " /tmp/foo "] {
            assert_eq!(
                check(vec![text(" "), text(first), Part::Image(img.clone())])
                    .unwrap_err()
                    .0,
                "bad_request",
                "{first:?}"
            );
        }
        assert_eq!(
            check(vec![text("/review"), text(" x")]),
            Ok(Input::text("/review x"))
        );
        assert_eq!(check(vec![text("!"), text("ls")]), Ok(Input::text("!ls")));
        // The old form: its text kept as given, its paths made absolute.
        assert_eq!(
            Engine::checked_input(&Input::Text {
                text: "hi".into(),
                images: vec![img.clone()]
            }),
            Ok(Input::Text {
                text: "hi".into(),
                images: vec![img]
            })
        );
    }

    struct FakeHolder {
        _dir: tempfile::TempDir,
        engine: Engine,
        inputs: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    }

    fn box_screen(inner: &str) -> String {
        let rule = "─".repeat(40);
        format!("\x1b[2J\x1b[H{rule}\r\n❯ {inner}\r\n{rule}\r\n")
    }

    fn fake_holder(initial_screen: String, echo_submit: bool) -> FakeHolder {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;
        use toh_proto::{Decoder, Frame};

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("holder.sock");
        let transcript = dir.path().join("transcript.jsonl");
        std::fs::write(&transcript, "").unwrap();
        let listener = UnixListener::bind(&sock).unwrap();
        let inputs: Arc<std::sync::Mutex<Vec<Vec<u8>>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let rec = inputs.clone();
        let tx_path = transcript.clone();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut dec = Decoder::new();
            let mut buf = [0u8; 4096];
            let mut pasted = String::new();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                dec.push(&buf[..n]);
                while let Ok(Some(frame)) = dec.next_frame() {
                    match frame {
                        Frame::Attach(_) => {
                            let _ = stream.write_all(&Frame::Size { cols: 80, rows: 24 }.encode());
                            let _ = stream.write_all(
                                &Frame::Snapshot(initial_screen.as_bytes().to_vec()).encode(),
                            );
                        }
                        Frame::Input(b) => {
                            rec.lock().unwrap().push(b.clone());
                            if !echo_submit {
                                continue;
                            }
                            if b == key::CTRL_U {
                                pasted.clear();
                                let next = box_screen("");
                                let _ =
                                    stream.write_all(&Frame::Snapshot(next.into_bytes()).encode());
                            } else if let Ok(s) = std::str::from_utf8(&b)
                                && let Some(body) = s
                                    .strip_prefix("\x1b[200~")
                                    .and_then(|s| s.strip_suffix("\x1b[201~"))
                            {
                                pasted = body.to_string();
                                let next = box_screen(&pasted);
                                let _ =
                                    stream.write_all(&Frame::Snapshot(next.into_bytes()).encode());
                            } else if b == key::ENTER {
                                let line = json!({
                                    "type": "user",
                                    "uuid": "u-sent",
                                    "message": {"role": "user", "content": pasted},
                                });
                                let mut f = std::fs::OpenOptions::new()
                                    .append(true)
                                    .open(&tx_path)
                                    .unwrap();
                                writeln!(f, "{line}").unwrap();
                                let next = box_screen("");
                                let _ =
                                    stream.write_all(&Frame::Snapshot(next.into_bytes()).encode());
                            }
                        }
                        Frame::Detach => return,
                        _ => {}
                    }
                }
            }
        });
        let roots = Roots {
            toh_state: Some(dir.path().join("toh")),
            claude_config: dir.path().join("claude"),
        };
        let pane = Pane {
            id: "fake".into(),
            backend: None,
            hidden: None,
            cwd: dir.path().display().to_string(),
            shell_pid: u32::MAX,
            socket: sock,
        };
        let mut engine = Engine::open(roots, &pane, Out::new(Box::new(std::io::sink()))).unwrap();
        engine.state_dir = dir.path().join("state");
        engine.analyzer = None;
        engine.state = State::Idle;
        engine.tailer = Some(Tailer::new(&transcript));
        FakeHolder {
            _dir: dir,
            engine,
            inputs,
        }
    }

    #[test]
    fn after_idle_only_a_prompt_among_the_arguments_is_the_launch_prompt() {
        for (text, launch) in [("fix it", true), ("typed by hand", false)] {
            let mut h = fake_holder(box_screen(""), false);
            let e = &mut h.engine;
            e.launch_prompt_due = true;
            e.launch_args = vec!["--resume".into(), "s1".into(), "fix it".into()];
            e.see_launch_prompt();
            assert!(e.launch_prompt_due, "idle as it starts");
            e.apply_user_prompt_submit(&json!({"prompt_id": "p1", "prompt": text}), false);
            e.see_launch_prompt();
            assert_eq!(e.launch_turn, launch, "{text}");
            assert!(!e.launch_prompt_due);
            e.conn.detach();
        }
    }

    #[test]
    fn a_hook_queued_before_its_subscription_was_dropped_is_not_held() {
        let mut h = fake_holder(box_screen(""), false);
        h.engine.quiet = false;
        let (reply, claude) = std::os::unix::net::UnixStream::pair().unwrap();
        h.engine.on_hook(crate::hook::HookMsg {
            event: "Stop".into(),
            input: json!({"hook_event_name": "Stop"}),
            reply: Some(reply),
        });
        assert!(h.engine.pending_hooks.is_empty());
        let mut answer = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(claude), &mut answer).unwrap();
        assert_eq!(answer.trim(), r#"{"output":null}"#, "let go");
        h.engine.conn.detach();
    }

    #[test]
    fn a_blocked_prompt_put_back_is_cleared_but_not_a_draft_typed_by_hand() {
        let block = |h: &mut FakeHolder| {
            let (reply, _claude) = std::os::unix::net::UnixStream::pair().unwrap();
            h.engine
                .pending_hooks
                .push(crate::session::hooks::PendingHook {
                    id: "hook:1".into(),
                    event: "UserPromptSubmit".into(),
                    input: json!({"prompt": "hello"}),
                    reply,
                    busy: false,
                });
            let no = rpc::HookDecision::Block;
            h.engine
                .answer_hook("hook:1", no, Some("no"), None, None, None, None, None)
                .unwrap();
        };
        // Typed while the hook was held: still there, no key pressed.
        let mut h = fake_holder(box_screen("my draft"), false);
        block(&mut h);
        h.engine.clear_blocked_prompt();
        assert!(h.inputs.lock().unwrap().is_empty());
        h.engine.conn.detach();

        // The box was empty: what it shows afterwards is the blocked prompt.
        let mut h = fake_holder(box_screen(""), true);
        block(&mut h);
        h.engine.paste("hello").unwrap();
        h.engine.wait_screen(Duration::from_secs(2), |_, s| {
            recognize::input_text(s).filter(|t| t == "hello")
        });
        h.engine.clear_blocked_prompt();
        assert_eq!(h.inputs.lock().unwrap().last().unwrap(), key::CTRL_U);
        h.engine.conn.detach();
    }

    #[test]
    fn keep_draft_refuses_without_pressing_keys_when_box_has_text_or_cannot_be_read() {
        // Text input with a draft in the box: refused, zero keys written.
        let mut h = fake_holder(box_screen("half typed draft"), false);
        let err = h
            .engine
            .prompt_cmd(
                &Input::text("continue"),
                None,
                true,
                &rpc::PromptOutputSchema::Inherit,
            )
            .unwrap_err();
        assert_eq!(err, ("has_draft", "输入框里有未发送的内容".into()));
        assert!(h.inputs.lock().unwrap().is_empty());

        // Parts input (with image) with a draft: refused before pasting anything.
        let img = h._dir.path().join("a.png");
        std::fs::write(&img, b"png").unwrap();
        let parts = Input::Parts(vec![
            Part::Image(img.display().to_string()),
            Part::Text(" look".into()),
        ]);
        let err = h
            .engine
            .prompt_cmd(&parts, None, true, &rpc::PromptOutputSchema::Inherit)
            .unwrap_err();
        assert_eq!(err, ("has_draft", "输入框里有未发送的内容".into()));
        assert!(h.inputs.lock().unwrap().is_empty());
        h.engine.conn.detach();

        // /btw panel open: returns btw_open without pressing any key.
        let btw =
            "\x1b[2J\x1b[H  /btw why\r\n\r\n    because\r\n\r\n  Space, Enter, or Esc to close\r\n";
        let mut h = fake_holder(btw.into(), false);
        let err = h
            .engine
            .prompt_cmd(
                &Input::text("continue"),
                None,
                true,
                &rpc::PromptOutputSchema::Inherit,
            )
            .unwrap_err();
        assert_eq!(err.0, "btw_open");
        assert!(h.inputs.lock().unwrap().is_empty());
        h.engine.conn.detach();

        // Unrecognized screen (no input box): returns unrecognized_screen without pressing any key.
        let mut h = fake_holder("\x1b[2J\x1b[Hjust some text\r\n".into(), false);
        let err = h
            .engine
            .prompt_cmd(
                &Input::text("continue"),
                None,
                true,
                &rpc::PromptOutputSchema::Inherit,
            )
            .unwrap_err();
        assert_eq!(err.0, "unrecognized_screen");
        assert!(h.inputs.lock().unwrap().is_empty());
        h.engine.conn.detach();
    }

    #[test]
    fn keep_draft_sends_normally_when_box_is_empty_and_steer_is_unaffected() {
        // Dim placeholder in an otherwise empty box does not count as a draft.
        let mut h = fake_holder(box_screen("\x1b[0;2mTry \"edit\"\x1b[0m"), true);
        let res = h
            .engine
            .prompt_cmd(
                &Input::text("continue"),
                None,
                true,
                &rpc::PromptOutputSchema::Inherit,
            )
            .unwrap();
        assert_eq!(res["delivered_as"], "prompt");
        assert_eq!(res["uuid"], "u-sent");
        let sent = h.inputs.lock().unwrap().clone();
        assert_eq!(
            sent,
            vec![b"\x1b[200~continue\x1b[201~".to_vec(), key::ENTER.to_vec()]
        );
        h.engine.conn.detach();

        // if_busy=steer while busy takes the steer path even with keep_draft and a draft.
        let mut h = fake_holder(box_screen("draft"), true);
        h.engine.state = State::Busy;
        let res = h
            .engine
            .prompt_cmd(
                &Input::text("steer now"),
                Some(rpc::IfBusy::Steer),
                true,
                &rpc::PromptOutputSchema::Inherit,
            )
            .unwrap();
        assert_eq!(res["delivered_as"], "prompt");
        let sent = h.inputs.lock().unwrap().clone();
        assert_eq!(
            sent,
            vec![
                key::CTRL_U.to_vec(),
                b"\x1b[200~steer now\x1b[201~".to_vec(),
                key::ENTER.to_vec(),
            ]
        );
        h.engine.conn.detach();
    }

    #[test]
    fn rejected_prompt_preserves_inflight_schema_and_previous_structured_output() {
        let schema_a = crate::structured::CompiledSchema::compile(json!({
            "type": "object",
            "properties": { "a": { "type": "integer" } },
            "required": ["a"],
            "additionalProperties": false
        }))
        .unwrap();
        let schema_b = crate::structured::CompiledSchema::compile(json!({
            "type": "object",
            "properties": { "b": { "type": "string" } },
            "required": ["b"],
            "additionalProperties": false
        }))
        .unwrap();

        let mut h = fake_holder(box_screen("draft"), false);
        h.engine.set_initial_output_schema(Some(schema_a.clone()));
        // Complete one turn so `last_output` is populated.
        h.engine
            .structured
            .begin_turn(&rpc::PromptOutputSchema::Inherit);
        h.engine.structured.on_tool_call(json!({"a": 10})).unwrap();
        let mut turn1 =
            json!({"type": "turn_end", "last_text": "done", "aborted": false, "error": null});
        h.engine.finish_structured_turn(&mut turn1);
        assert_eq!(turn1["structured_output"], json!({"a": 10}));

        // Start an in-flight turn with schema_a and mark session Busy.
        h.engine
            .structured
            .begin_turn(&rpc::PromptOutputSchema::Inherit);
        h.engine.state = State::Busy;

        // 1) `not_idle` prompt with schema_b or Disable must NOT touch active schema or last_output.
        let err = h
            .engine
            .prompt_cmd(
                &Input::text("second"),
                None,
                false,
                &rpc::PromptOutputSchema::Set(schema_b.clone()),
            )
            .unwrap_err();
        assert_eq!(err.0, "not_idle");
        let err_disable = h
            .engine
            .prompt_cmd(
                &Input::text("second-null"),
                None,
                false,
                &rpc::PromptOutputSchema::Disable,
            )
            .unwrap_err();
        assert_eq!(err_disable.0, "not_idle");
        assert_eq!(h.engine.structured.active_schema(), Some(&schema_a));
        assert_eq!(
            h.engine.structured.status_json(false)["last_output"],
            json!({"a": 10})
        );
        // In-flight turn still accepts schema_a and rejects schema_b.
        assert!(h.engine.structured.on_tool_call(json!({"b": "x"})).is_err());
        assert!(h.engine.structured.on_tool_call(json!({"a": 20})).is_ok());

        // Finish in-flight turn and verify schema_a output arrived intact.
        let mut turn2 =
            json!({"type": "turn_end", "last_text": "done", "aborted": false, "error": null});
        h.engine.finish_structured_turn(&mut turn2);
        assert_eq!(turn2["structured_output"], json!({"a": 20}));

        // 2) `has_draft` rejection while idle must NOT touch active schema or last_output.
        h.engine.state = State::Idle;
        let err = h
            .engine
            .prompt_cmd(
                &Input::text("third"),
                None,
                true,
                &rpc::PromptOutputSchema::Set(schema_b.clone()),
            )
            .unwrap_err();
        assert_eq!(err.0, "has_draft");
        assert_eq!(h.engine.structured.active_schema(), Some(&schema_a));
        assert_eq!(
            h.engine.structured.status_json(false)["last_output"],
            json!({"a": 20})
        );

        // 3) `guardrail_reached` rejection must NOT touch active schema or last_output.
        h.engine.set_initial_limits(Some(1), None);
        h.engine.guardrails.record_turn_end();
        let err = h
            .engine
            .prompt_cmd(
                &Input::text("fourth"),
                None,
                false,
                &rpc::PromptOutputSchema::Set(schema_b),
            )
            .unwrap_err();
        assert_eq!(err.0, "guardrail_reached");
        assert_eq!(h.engine.structured.active_schema(), Some(&schema_a));
        assert_eq!(
            h.engine.structured.status_json(false)["last_output"],
            json!({"a": 20})
        );
        h.engine.conn.detach();
    }

    #[test]
    fn prompt_output_schema_null_disables_for_single_turn_and_restores() {
        let schema_a = crate::structured::CompiledSchema::compile(json!({
            "type": "object",
            "properties": { "a": { "type": "integer" } },
            "required": ["a"],
            "additionalProperties": false
        }))
        .unwrap();

        let mut h = fake_holder(box_screen(""), false);
        h.engine.set_initial_output_schema(Some(schema_a.clone()));
        h.engine.state = State::Idle;

        // `!` and `/btw` reject `Set(_)`.
        let err_bang = h
            .engine
            .prompt_cmd(
                &Input::text("!echo hi"),
                None,
                false,
                &rpc::PromptOutputSchema::Set(schema_a.clone()),
            )
            .unwrap_err();
        assert_eq!(err_bang.0, "bad_request");
        let err_btw = h
            .engine
            .prompt_cmd(
                &Input::text("/btw quick question"),
                None,
                false,
                &rpc::PromptOutputSchema::Set(schema_a.clone()),
            )
            .unwrap_err();
        assert_eq!(err_btw.0, "bad_request");

        // Disable structured output for a single turn.
        h.engine
            .begin_structured_turn(&rpc::PromptOutputSchema::Disable)
            .unwrap();
        assert_eq!(h.engine.structured.active_schema(), None);
        // Opening the turn must not re-enable `session_schema`.
        h.engine.structured.ensure_turn_started();
        assert_eq!(h.engine.structured.active_schema(), None);

        // Finishing the turn emits neither `structured_output` nor `structured_output_error`
        // and restores `session_schema` for subsequent turns.
        let mut turn_end =
            json!({"type": "turn_end", "last_text": "plain text", "aborted": false, "error": null});
        h.engine.finish_structured_turn(&mut turn_end);
        assert!(turn_end.get("structured_output").is_none());
        assert!(turn_end.get("structured_output_error").is_none());
        assert_eq!(h.engine.structured.active_schema(), Some(&schema_a));

        // Subsequent inherited turn uses `session_schema` again; invalid text emits only
        // `structured_output_error` (never `structured_output: null`).
        h.engine
            .begin_structured_turn(&rpc::PromptOutputSchema::Inherit)
            .unwrap();
        assert_eq!(h.engine.structured.active_schema(), Some(&schema_a));
        let mut bad_turn =
            json!({"type": "turn_end", "last_text": "not json", "aborted": false, "error": null});
        h.engine.finish_structured_turn(&mut bad_turn);
        assert!(bad_turn.get("structured_output").is_none());
        assert!(bad_turn["structured_output_error"].is_string());

        // Aborted turn omits both fields.
        h.engine
            .begin_structured_turn(&rpc::PromptOutputSchema::Inherit)
            .unwrap();
        let mut aborted_turn =
            json!({"type": "turn_end", "last_text": "partial", "aborted": true, "error": null});
        h.engine.finish_structured_turn(&mut aborted_turn);
        assert!(aborted_turn.get("structured_output").is_none());
        assert!(aborted_turn.get("structured_output_error").is_none());

        h.engine.conn.detach();
    }

    #[test]
    fn answer_permission_interrupt_false_without_hook_returns_unsupported() {
        let mut h = fake_holder(box_screen(""), false);
        h.engine.state = State::Waiting {
            kind: WaitKind::Permission,
            waiting_for: "permission prompt".into(),
        };
        h.engine.announced = Some(Announced::Request("toolu_1".into()));
        h.engine.requests.push(HookRequest {
            id: "toolu_1".into(),
            tool_name: "Bash".into(),
            input: json!({"command": "echo hi"}),
            agent_id: None,
            at: Instant::now(),
            away_since: None,
            reply: None,
            in_tool: false,
        });
        let err = h
            .engine
            .answer_permission("toolu_1", &Decision::Deny, None, Some(false), None, None)
            .unwrap_err();
        assert_eq!(err.0, "unsupported");
        assert!(h.inputs.lock().unwrap().is_empty());
        h.engine.conn.detach();
    }

    #[test]
    fn serve_input_answers_malformed_answer_hook_ahead_of_deferred_commands() {
        let mut h = fake_holder(box_screen(""), false);
        let buf = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        struct SharedBuf(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for SharedBuf {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(data);
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        h.engine.out = Out::new(Box::new(SharedBuf(buf.clone())));
        let (tx, rx) = mpsc::channel();
        h.engine.input = Some(rx);
        // Simulate a deferred command already queued behind an in-flight command.
        h.engine
            .deferred
            .push_back(r#"{"id":"s1","type":"steer","text":"next"}"#.into());
        // Send a malformed answer_hook (misspelled decision) while deferred is non-empty.
        tx.send(
            r#"{"id":"ah-bad","type":"answer_hook","request_id":"hook:1","decision":"alow"}"#
                .into(),
        )
        .unwrap();
        h.engine.serve_input();

        let emitted = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let resp: Value = serde_json::from_str(emitted.trim()).unwrap();
        assert_eq!(resp["id"], "ah-bad");
        assert_eq!(resp["command"], "answer_hook");
        assert_eq!(resp["success"], false);
        assert_eq!(resp["error"]["code"], "bad_request");
        // The deferred command remains queued in order.
        assert_eq!(h.engine.deferred.len(), 1);
        h.engine.conn.detach();
    }
}
