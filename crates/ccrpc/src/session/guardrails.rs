//! Execution guardrails (`--max-turns`, `--max-budget-usd`) enforced by ccrpc (ADR-0004).

use serde_json::{Value, json};

/// Why a turn ended, matching Claude Agent SDK result stop reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTurns,
    MaxBudgetUsd,
    Aborted,
    Error,
}

impl StopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::EndTurn => "end_turn",
            StopReason::MaxTurns => "max_turns",
            StopReason::MaxBudgetUsd => "max_budget_usd",
            StopReason::Aborted => "aborted",
            StopReason::Error => "error",
        }
    }
}

/// Cumulative turn & cost accounting for a controlled Session.
#[derive(Debug, Clone, Default)]
pub struct Guardrails {
    pub max_turns: Option<u64>,
    pub max_budget_usd: Option<f64>,
    pub turns_completed: u64,
    pub total_cost_usd: f64,
    budget_tripped_mid_turn: bool,
}

impl Guardrails {
    pub fn new(max_turns: Option<u64>, max_budget_usd: Option<f64>) -> Self {
        Self {
            max_turns,
            max_budget_usd,
            turns_completed: 0,
            total_cost_usd: 0.0,
            budget_tripped_mid_turn: false,
        }
    }

    /// Updates limits at runtime (`Some(v)` sets, `Some(None)` clears, `None` leaves unchanged).
    pub fn update(&mut self, max_turns: Option<Option<u64>>, max_budget_usd: Option<Option<f64>>) {
        if let Some(t) = max_turns {
            self.max_turns = t;
        }
        if let Some(b) = max_budget_usd {
            self.max_budget_usd = b;
        }
    }

    /// Checks whether a new prompt may be submitted under current guardrails.
    pub fn check_before_prompt(&self) -> Result<(), (&'static str, String)> {
        if let Some(max) = self.max_turns
            && self.turns_completed >= max
        {
            return Err((
                "guardrail_reached",
                format!("已达到 max_turns 上限（{}/{max}）", self.turns_completed),
            ));
        }
        if let Some(max) = self.max_budget_usd
            && self.total_cost_usd >= max
        {
            return Err((
                "guardrail_reached",
                format!(
                    "已达到 max_budget_usd 上限（${:.6} / ${:.6}）",
                    self.total_cost_usd, max
                ),
            ));
        }
        Ok(())
    }

    /// Whether cumulative session cost + `in_flight_turn_cost` reaches `max_budget_usd`.
    pub fn budget_exceeded(&self, in_flight_turn_cost: f64) -> bool {
        self.max_budget_usd
            .is_some_and(|limit| self.total_cost_usd + in_flight_turn_cost >= limit)
    }

    /// Marks that the current turn was aborted because `max_budget_usd` was reached mid-turn.
    pub fn note_mid_turn_budget_trip(&mut self) {
        self.budget_tripped_mid_turn = true;
    }

    /// Whether a mid-turn budget trip has already been triggered for the active turn.
    pub fn mid_turn_budget_tripped(&self) -> bool {
        self.budget_tripped_mid_turn
    }

    /// Accounts for a completed turn and determines its `stop_reason`.
    pub fn on_turn_end(
        &mut self,
        aborted: bool,
        has_error: bool,
        turn_cost: Option<f64>,
    ) -> StopReason {
        self.turns_completed += 1;
        if let Some(c) = turn_cost
            && c.is_finite()
            && c > 0.0
        {
            self.total_cost_usd += c;
        }
        let tripped = std::mem::take(&mut self.budget_tripped_mid_turn);
        if tripped
            || self
                .max_budget_usd
                .is_some_and(|limit| self.total_cost_usd >= limit)
        {
            StopReason::MaxBudgetUsd
        } else if has_error {
            StopReason::Error
        } else if aborted {
            StopReason::Aborted
        } else if self
            .max_turns
            .is_some_and(|limit| self.turns_completed >= limit)
        {
            StopReason::MaxTurns
        } else {
            StopReason::EndTurn
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "max_turns": self.max_turns,
            "max_budget_usd": self.max_budget_usd,
            "turns_completed": self.turns_completed,
            "total_cost_usd": (self.total_cost_usd * 1e6).round() / 1e6,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_max_turns_and_reports_stop_reason() {
        let mut g = Guardrails::new(Some(2), None);
        assert!(g.check_before_prompt().is_ok());
        assert_eq!(g.on_turn_end(false, false, Some(0.01)), StopReason::EndTurn);
        assert!(g.check_before_prompt().is_ok());
        assert_eq!(
            g.on_turn_end(false, false, Some(0.02)),
            StopReason::MaxTurns
        );
        let err = g.check_before_prompt().unwrap_err();
        assert_eq!(err.0, "guardrail_reached");
        assert!(err.1.contains("max_turns"));

        // Raising the limit unlocks further prompts.
        g.update(Some(Some(3)), None);
        assert!(g.check_before_prompt().is_ok());
    }

    #[test]
    fn enforces_max_budget_mid_turn_and_at_turn_end() {
        let mut g = Guardrails::new(None, Some(0.05));
        assert!(!g.budget_exceeded(0.02));
        assert_eq!(g.on_turn_end(false, false, Some(0.02)), StopReason::EndTurn);
        assert!(g.budget_exceeded(0.03));
        g.note_mid_turn_budget_trip();
        // Even though the turn was aborted by ccrpc, stop_reason reports max_budget_usd.
        assert_eq!(
            g.on_turn_end(true, false, Some(0.035)),
            StopReason::MaxBudgetUsd
        );
        let err = g.check_before_prompt().unwrap_err();
        assert_eq!(err.0, "guardrail_reached");
        assert!(err.1.contains("max_budget_usd"));
    }

    #[test]
    fn error_and_aborted_take_precedence_when_limits_not_hit() {
        let mut g = Guardrails::new(Some(5), Some(10.0));
        assert_eq!(g.on_turn_end(false, true, Some(0.01)), StopReason::Error);
        assert_eq!(g.on_turn_end(true, false, Some(0.01)), StopReason::Aborted);
    }
}
