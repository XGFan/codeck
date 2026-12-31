//! Independent cost and turn ledger (`GuardrailLedger`) for `ccrpc` guardrails.
//!
//! # Definitions (ADR-0004)
//! - **One turn**: one completed main-line turn (`turn_end` in live operation; `system/turn_duration`
//!   in transcript history). Multiple tool calls and API round-trips within a single user prompt
//!   belong to that 1 turn. Local commands that do not open a turn (`/status`, `/cost`, `/btw`,
//!   `/model` panel) do not count as turns.
//! - **Cost**: cumulative USD cost across ALL assistant messages in the Session — both main-line
//!   and subagent runs, including background subagent usage arriving after the main-line turn has
//!   ended. Each message id is deduplicated by [`crate::tail::Tailer`].
//! - **Unknown pricing**: when `max_budget_usd` is enabled and any message with non-zero tokens
//!   cannot be priced (unknown model and no `logged_cost`), cost is marked unknown (`None`) rather
//!   than silently treated as `0.0`, and the guardrail errors / aborts explicitly.
//! - **Continuity**: on `attach` or `--resume`, the ledger is seeded from existing transcript
//!   history (`TxEvent::TurnEnd` and `TxEvent::Usage` for main + subagents). On `--fork`, copied
//!   origin entries are suppressed so limits govern the forked Session's new work. On `/clear` or
//!   moving a conversation to a background process, cumulative totals are preserved.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use transcript::pricing::{PriceTable, Usage};

use crate::rpc::LimitUpdate;

/// Backoff between mid-turn abort retries when an earlier abort attempt did not stop the turn
/// (e.g., an overlay absorbed Esc or the Session stayed busy).
const ABORT_RETRY_BACKOFF: Duration = Duration::from_secs(2);

/// Active turn and USD budget limits.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GuardrailLimits {
    pub max_turns: Option<u64>,
    pub max_budget_usd: Option<f64>,
}

/// Reason a guardrail stopped or capped a turn (emitted as `turn_end.stop_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardrailStop {
    MaxTurns,
    MaxBudgetUsd,
    BudgetUnknownPricing,
}

impl GuardrailStop {
    pub fn as_str(self) -> &'static str {
        match self {
            GuardrailStop::MaxTurns => "max_turns",
            GuardrailStop::MaxBudgetUsd => "max_budget_usd",
            GuardrailStop::BudgetUnknownPricing => "budget_unknown_pricing",
        }
    }
}

/// Independent Session-level turn and cost ledger.
pub struct GuardrailLedger {
    limits: GuardrailLimits,
    turns_used: u64,
    /// Cumulative main-line USD cost; `None` once any main-line message has unknown pricing.
    main_cost_usd: Option<f64>,
    /// Cumulative subagent USD cost; `None` once any subagent message has unknown pricing.
    subagent_cost_usd: Option<f64>,
    /// First model name encountered whose pricing could not be computed (with non-zero tokens).
    unknown_pricing_model: Option<String>,
    /// Mid-turn budget/pricing breach waiting for a confirmed `abort()`.
    pending_abort: Option<GuardrailStop>,
    /// Mid-turn abort confirmed to have stopped the turn; attached to the turn's `turn_end`.
    confirmed_abort: Option<GuardrailStop>,
    /// When the last failed mid-turn abort attempt finished (backoff).
    last_abort_attempt: Option<Instant>,
    prices: PriceTable,
}

impl GuardrailLedger {
    pub fn new() -> Self {
        Self::with_prices(PriceTable::embedded())
    }

    pub fn with_prices(prices: PriceTable) -> Self {
        Self {
            limits: GuardrailLimits::default(),
            turns_used: 0,
            main_cost_usd: Some(0.0),
            subagent_cost_usd: Some(0.0),
            unknown_pricing_model: None,
            pending_abort: None,
            confirmed_abort: None,
            last_abort_attempt: None,
            prices,
        }
    }

    pub fn set_initial_limits(&mut self, max_turns: Option<u64>, max_budget_usd: Option<f64>) {
        self.limits = GuardrailLimits {
            max_turns,
            max_budget_usd,
        };
    }

    #[cfg(test)]
    pub fn turns_used(&self) -> u64 {
        self.turns_used
    }

    /// Total cumulative USD cost (main + subagents), or `None` if any counted message had unknown
    /// pricing.
    pub fn total_cost_usd(&self) -> Option<f64> {
        match (self.main_cost_usd, self.subagent_cost_usd) {
            (Some(m), Some(s)) => Some(m + s),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn unknown_pricing_model(&self) -> Option<&str> {
        self.unknown_pricing_model.as_deref()
    }

    /// Seeds one completed historical turn (from `system/turn_duration` during transcript replay).
    pub fn seed_turn(&mut self) {
        self.turns_used = self.turns_used.saturating_add(1);
    }

    /// Seeds one historical usage entry (main or subagent) without arming mid-turn abort.
    pub fn seed_usage(
        &mut self,
        main: bool,
        model: Option<&str>,
        usage: &Usage,
        logged_cost: Option<f64>,
    ) {
        self.accumulate_usage(main, model, usage, logged_cost);
    }

    /// Records a live `TxEvent::Usage` (main line OR background subagent, whether a main-line turn
    /// is currently active or idle).
    ///
    /// If `max_budget_usd` is enabled and this usage breaches the budget or has unknown pricing
    /// while a turn is active, arms `pending_abort` and returns the breach reason.
    pub fn record_usage(
        &mut self,
        main: bool,
        model: Option<&str>,
        usage: &Usage,
        logged_cost: Option<f64>,
        turn_active: bool,
    ) -> Option<GuardrailStop> {
        self.accumulate_usage(main, model, usage, logged_cost);
        let breach = self.budget_breach();
        if turn_active && let Some(reason) = breach {
            // Do not overwrite an already-armed breach with a different one, unless upgrading to
            // UnknownPricing/MaxBudgetUsd when none was armed.
            self.pending_abort.get_or_insert(reason);
        }
        breach
    }

    fn accumulate_usage(
        &mut self,
        main: bool,
        model: Option<&str>,
        usage: &Usage,
        logged_cost: Option<f64>,
    ) {
        let slot = if main {
            &mut self.main_cost_usd
        } else {
            &mut self.subagent_cost_usd
        };
        match self.prices.cost(model, usage, logged_cost) {
            Some(c) => {
                if let Some(acc) = slot {
                    *acc += c;
                }
            }
            None => {
                *slot = None;
                if self.unknown_pricing_model.is_none() {
                    let label = model
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("<unknown>")
                        .to_string();
                    self.unknown_pricing_model = Some(label);
                }
            }
        }
    }

    /// Whether the budget limit is currently breached (either unknown pricing or `cost >= limit`).
    pub fn budget_breach(&self) -> Option<GuardrailStop> {
        let limit = self.limits.max_budget_usd?;
        if self.unknown_pricing_model.is_some() {
            return Some(GuardrailStop::BudgetUnknownPricing);
        }
        match self.total_cost_usd() {
            Some(cost) if cost >= limit => Some(GuardrailStop::MaxBudgetUsd),
            None => Some(GuardrailStop::BudgetUnknownPricing),
            _ => None,
        }
    }

    /// Returns the pending mid-turn abort reason if an abort should be attempted now.
    pub fn pending_abort_now(&self, now: Instant) -> Option<GuardrailStop> {
        let reason = self.pending_abort?;
        if self
            .last_abort_attempt
            .is_some_and(|t| now.duration_since(t) < ABORT_RETRY_BACKOFF)
        {
            return None;
        }
        Some(reason)
    }

    /// Whether a mid-turn abort is still pending (not yet consumed by `turn_end`).
    pub fn has_pending_abort(&self) -> bool {
        self.pending_abort.is_some()
    }

    /// Marks that a mid-turn abort attempt was confirmed to have stopped the turn.
    pub fn confirm_abort(&mut self, reason: GuardrailStop) {
        self.pending_abort = None;
        self.last_abort_attempt = None;
        self.confirmed_abort = Some(reason);
    }

    /// Marks that a mid-turn abort attempt failed to stop the turn; keeps `pending_abort` armed
    /// (NOT finalized) with a short retry backoff.
    pub fn note_abort_failed(&mut self, now: Instant) {
        self.last_abort_attempt = Some(now);
    }

    /// Records the completion of a main-line turn (`turn_end`).
    /// Returns the `stop_reason` to attach to `turn_end`, if any guardrail triggered or was reached.
    pub fn record_turn_end(&mut self) -> Option<GuardrailStop> {
        self.turns_used = self.turns_used.saturating_add(1);
        self.pending_abort = None;
        self.last_abort_attempt = None;
        if let Some(reason) = self.confirmed_abort.take() {
            return Some(reason);
        }
        if let Some(reason) = self.budget_breach() {
            return Some(reason);
        }
        if self
            .limits
            .max_turns
            .is_some_and(|max| self.turns_used >= max)
        {
            return Some(GuardrailStop::MaxTurns);
        }
        None
    }

    /// Checks whether a new `prompt` or `steer` is allowed under the current limits.
    ///
    /// - For `prompt` (after waiting for any previous turn to finish): `turn_active` is `false`.
    /// - For `steer` (while busy): `turn_active` is `true`, so an active turn consuming the final
    ///   allowed turn blocks `steer` (preventing a queued steer from starting an extra turn).
    pub fn check_before_input(
        &self,
        turn_active: bool,
    ) -> std::result::Result<(), (&'static str, String)> {
        if let Some(limit) = self.limits.max_budget_usd {
            if let Some(model) = &self.unknown_pricing_model {
                return Err((
                    "guardrail_reached",
                    format!(
                        "已启用费用上限（${limit:.6}），但模型 {model} 价格未知，无法核算美元费用"
                    ),
                ));
            }
            match self.total_cost_usd() {
                Some(cost) if cost >= limit => {
                    return Err((
                        "guardrail_reached",
                        format!("已达到费用上限：累计 ${cost:.6} >= 上限 ${limit:.6}"),
                    ));
                }
                None => {
                    return Err((
                        "guardrail_reached",
                        format!("已启用费用上限（${limit:.6}），但累计费用无法核算"),
                    ));
                }
                _ => {}
            }
        }
        if let Some(max) = self.limits.max_turns {
            let effective = self.turns_used.saturating_add(u64::from(turn_active));
            if effective >= max {
                return Err((
                    "guardrail_reached",
                    if turn_active && self.turns_used < max {
                        format!("已达到轮次上限：当前进行中的一轮将用满 {max} 轮上限，不能再插话")
                    } else {
                        format!("已达到轮次上限：已用 {} / {max} 轮", self.turns_used)
                    },
                ));
            }
        }
        Ok(())
    }

    /// Updates limits via `set_limits` and returns the current limits + ledger totals snapshot.
    pub fn set_limits(
        &mut self,
        max_turns: LimitUpdate<u64>,
        max_budget_usd: LimitUpdate<f64>,
        turn_active: bool,
    ) -> Value {
        match max_turns {
            LimitUpdate::Keep => {}
            LimitUpdate::Clear => self.limits.max_turns = None,
            LimitUpdate::Set(v) => self.limits.max_turns = Some(v),
        }
        match max_budget_usd {
            LimitUpdate::Keep => {}
            LimitUpdate::Clear => self.limits.max_budget_usd = None,
            LimitUpdate::Set(v) => self.limits.max_budget_usd = Some(v),
        }
        match self.budget_breach() {
            Some(reason) if turn_active => {
                self.pending_abort.get_or_insert(reason);
                self.last_abort_attempt = None;
            }
            None => {
                self.pending_abort = None;
                self.last_abort_attempt = None;
            }
            Some(_) => {}
        }
        self.status_json()
    }

    pub fn status_json(&self) -> Value {
        let round6 = |c: f64| (c * 1e6).round() / 1e6;
        json!({
            "max_turns": self.limits.max_turns,
            "max_budget_usd": self.limits.max_budget_usd,
            "turns_used": self.turns_used,
            "cost_usd": self.total_cost_usd().map(round6),
            "main_cost_usd": self.main_cost_usd.map(round6),
            "subagent_cost_usd": self.subagent_cost_usd.map(round6),
            "unknown_pricing_model": self.unknown_pricing_model,
        })
    }
}

impl Default for GuardrailLedger {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_prices() -> PriceTable {
        PriceTable::from_litellm(
            r#"{
                "claude-test": {
                    "input_cost_per_token": 0.001,
                    "output_cost_per_token": 0.01
                }
            }"#,
        )
        .unwrap()
    }

    fn usage(input: f64, output: f64) -> Usage {
        Usage::from_tokens(input, output, 0.0, 0.0, 0.0, false)
    }

    #[test]
    fn turn_limit_counts_completed_turns_and_blocks_next_prompt_and_steer() {
        let mut ledger = GuardrailLedger::with_prices(test_prices());
        ledger.set_initial_limits(Some(2), None);

        // Before turn 1 (idle): allowed.
        assert!(ledger.check_before_input(false).is_ok());
        // During turn 1 (busy): 0 + 1 < 2 -> steer allowed.
        assert!(ledger.check_before_input(true).is_ok());

        // Turn 1 ends -> 1/2, no stop_reason yet.
        assert_eq!(ledger.record_turn_end(), None);
        assert_eq!(ledger.turns_used(), 1);
        assert!(ledger.check_before_input(false).is_ok());

        // During turn 2 (busy): 1 + 1 >= 2 -> steer BLOCKED so it cannot spawn turn 3!
        let err = ledger.check_before_input(true).unwrap_err();
        assert_eq!(err.0, "guardrail_reached");

        // Turn 2 ends -> 2/2, stop_reason = max_turns.
        assert_eq!(ledger.record_turn_end(), Some(GuardrailStop::MaxTurns));
        assert_eq!(ledger.turns_used(), 2);

        // Next prompt (idle) is blocked.
        let err = ledger.check_before_input(false).unwrap_err();
        assert_eq!(err.0, "guardrail_reached");

        // Raising max_turns via set_limits unblocks prompts.
        let st = ledger.set_limits(LimitUpdate::Set(3), LimitUpdate::Keep, false);
        assert_eq!(st["max_turns"], 3);
        assert_eq!(st["turns_used"], 2);
        assert!(ledger.check_before_input(false).is_ok());
    }

    #[test]
    fn unknown_model_pricing_errors_and_aborts_when_budget_limit_enabled() {
        let mut ledger = GuardrailLedger::with_prices(test_prices());
        ledger.set_initial_limits(None, Some(1.0));

        // Usage for an unknown model (tokens > 0, no logged_cost) MUST NOT be treated as 0.0.
        let breach = ledger.record_usage(
            true,
            Some("claude-unknown-99"),
            &usage(100.0, 50.0),
            None,
            true,
        );
        assert_eq!(breach, Some(GuardrailStop::BudgetUnknownPricing));
        assert_eq!(ledger.total_cost_usd(), None);
        assert_eq!(ledger.unknown_pricing_model(), Some("claude-unknown-99"));
        assert_eq!(
            ledger.pending_abort_now(Instant::now()),
            Some(GuardrailStop::BudgetUnknownPricing)
        );

        // Pre-prompt check also rejects with guardrail_reached and mentions the model.
        let err = ledger.check_before_input(false).unwrap_err();
        assert_eq!(err.0, "guardrail_reached");
        assert!(err.1.contains("claude-unknown-99"), "{}", err.1);

        // Clearing max_budget_usd clears the pending abort and unblocks input.
        let st = ledger.set_limits(LimitUpdate::Keep, LimitUpdate::Clear, true);
        assert!(st["max_budget_usd"].is_null());
        assert!(st["cost_usd"].is_null());
        assert_eq!(st["unknown_pricing_model"], "claude-unknown-99");
        assert_eq!(ledger.pending_abort_now(Instant::now()), None);
        assert!(ledger.check_before_input(false).is_ok());
    }

    #[test]
    fn unknown_pricing_without_budget_limit_does_not_block_until_budget_is_set() {
        let mut ledger = GuardrailLedger::with_prices(test_prices());
        let breach =
            ledger.record_usage(true, Some("claude-mystery"), &usage(10.0, 10.0), None, true);
        assert_eq!(breach, None);
        assert!(ledger.check_before_input(false).is_ok());

        // Enabling max_budget_usd later immediately detects unknown pricing.
        ledger.set_limits(LimitUpdate::Keep, LimitUpdate::Set(5.0), true);
        assert_eq!(
            ledger.pending_abort_now(Instant::now()),
            Some(GuardrailStop::BudgetUnknownPricing)
        );
        assert_eq!(
            ledger.check_before_input(false).unwrap_err().0,
            "guardrail_reached"
        );
    }

    #[test]
    fn mid_turn_abort_is_not_finalized_until_confirmed() {
        let mut ledger = GuardrailLedger::with_prices(test_prices());
        ledger.set_initial_limits(None, Some(0.5));
        let t0 = Instant::now();

        // 100 output tokens * $0.01 = $1.00 >= $0.50 -> arms pending_abort.
        let breach = ledger.record_usage(true, Some("claude-test"), &usage(0.0, 100.0), None, true);
        assert_eq!(breach, Some(GuardrailStop::MaxBudgetUsd));
        assert_eq!(
            ledger.pending_abort_now(t0),
            Some(GuardrailStop::MaxBudgetUsd)
        );

        // First abort attempt fails (e.g., overlay absorbed Esc): still pending, backed off.
        ledger.note_abort_failed(t0);
        assert_eq!(ledger.pending_abort_now(t0), None);
        assert_eq!(
            ledger.pending_abort_now(t0 + ABORT_RETRY_BACKOFF),
            Some(GuardrailStop::MaxBudgetUsd)
        );

        // Second attempt succeeds and confirms turn stopped.
        ledger.confirm_abort(GuardrailStop::MaxBudgetUsd);
        assert_eq!(ledger.pending_abort_now(t0 + ABORT_RETRY_BACKOFF), None);

        // When turn_end arrives, it carries stop_reason = max_budget_usd.
        assert_eq!(ledger.record_turn_end(), Some(GuardrailStop::MaxBudgetUsd));
    }

    #[test]
    fn background_subagent_cost_after_main_turn_ends_is_accounted() {
        let mut ledger = GuardrailLedger::with_prices(test_prices());
        ledger.set_initial_limits(None, Some(1.0));

        // Main turn spends $0.60 (60 output tokens * $0.01) and finishes cleanly.
        assert_eq!(
            ledger.record_usage(true, Some("claude-test"), &usage(0.0, 60.0), None, true),
            None
        );
        assert_eq!(ledger.record_turn_end(), None);
        assert!(ledger.check_before_input(false).is_ok());

        // Background subagent finishes AFTER main turn ended (turn_active = false), spending $0.50.
        let breach =
            ledger.record_usage(false, Some("claude-test"), &usage(0.0, 50.0), None, false);
        assert_eq!(breach, Some(GuardrailStop::MaxBudgetUsd));
        // Does not arm mid-turn abort because no main turn is active.
        assert_eq!(ledger.pending_abort_now(Instant::now()), None);

        // Total cost is now $1.10 >= $1.00, so next prompt AND steer are blocked!
        let st = ledger.status_json();
        assert_eq!(st["cost_usd"], 1.1);
        assert_eq!(st["main_cost_usd"], 0.6);
        assert_eq!(st["subagent_cost_usd"], 0.5);
        assert_eq!(
            ledger.check_before_input(false).unwrap_err().0,
            "guardrail_reached"
        );
        assert_eq!(
            ledger.check_before_input(true).unwrap_err().0,
            "guardrail_reached"
        );
    }

    #[test]
    fn reconnect_and_resume_seeding_preserves_prior_turns_and_costs() {
        let mut ledger = GuardrailLedger::with_prices(test_prices());
        ledger.set_initial_limits(Some(3), Some(1.0));

        // Seed 2 historical turns, $0.40 main + $0.30 subagent.
        ledger.seed_turn();
        ledger.seed_usage(true, Some("claude-test"), &usage(0.0, 40.0), None);
        ledger.seed_turn();
        ledger.seed_usage(false, Some("claude-test"), &usage(0.0, 30.0), None);

        assert_eq!(ledger.turns_used(), 2);
        let st = ledger.status_json();
        assert_eq!(st["cost_usd"], 0.7);
        assert_eq!(st["main_cost_usd"], 0.4);
        assert_eq!(st["subagent_cost_usd"], 0.3);
        // 2 < 3 turns and $0.70 < $1.00 -> 1 more turn allowed.
        assert!(ledger.check_before_input(false).is_ok());

        // Turn 3 spends $0.40 -> hits budget ($1.10 >= $1.00) and turns (3 >= 3).
        assert_eq!(
            ledger.record_usage(true, Some("claude-test"), &usage(0.0, 40.0), None, true),
            Some(GuardrailStop::MaxBudgetUsd)
        );
        assert_eq!(ledger.record_turn_end(), Some(GuardrailStop::MaxBudgetUsd));
        assert_eq!(ledger.turns_used(), 3);
        assert_eq!(
            ledger.check_before_input(false).unwrap_err().0,
            "guardrail_reached"
        );
    }

    #[test]
    fn set_limits_supports_partial_update_clear_and_readonly_query() {
        let mut ledger = GuardrailLedger::with_prices(test_prices());
        let st = ledger.set_limits(LimitUpdate::Set(5), LimitUpdate::Keep, false);
        assert_eq!(st["max_turns"], 5);
        assert!(st["max_budget_usd"].is_null());

        let st = ledger.set_limits(LimitUpdate::Keep, LimitUpdate::Set(2.5), false);
        assert_eq!(st["max_turns"], 5);
        assert_eq!(st["max_budget_usd"], 2.5);

        // Read-only query with Keep / Keep.
        let st = ledger.set_limits(LimitUpdate::Keep, LimitUpdate::Keep, false);
        assert_eq!(st["max_turns"], 5);
        assert_eq!(st["max_budget_usd"], 2.5);

        // Clear max_turns only.
        let st = ledger.set_limits(LimitUpdate::Clear, LimitUpdate::Keep, false);
        assert!(st["max_turns"].is_null());
        assert_eq!(st["max_budget_usd"], 2.5);
    }
}
