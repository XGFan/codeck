//! The turn and Cost limits (`--max-turns`, `--max-budget-usd`, `set_limits`) and the ledger they
//! are checked against (ADR-0004): every `turn_end`, and the usage of every message, the Main
//! Line's and Subagents', whenever it comes.

use serde_json::{Value, json};
use transcript::pricing::{PriceTable, Usage};

use crate::rpc::LimitUpdate;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Limits {
    max_turns: Option<u64>,
    max_budget_usd: Option<f64>,
}

/// Cost to the millionth, as it is reported and checked: a sum of prices in binary falls just short of
/// the round number it stands for.
fn round6(usd: f64) -> f64 {
    (usd * 1e6).round() / 1e6
}

/// Which limit is reached (`turn_end.stop_reason`).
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

pub struct GuardrailLedger {
    limits: Limits,
    turns_used: u64,
    /// `None` once a message had no known price; likewise below.
    main_cost_usd: Option<f64>,
    subagent_cost_usd: Option<f64>,
    /// The first model without a known price.
    unknown_pricing_model: Option<String>,
    /// History: the turn being read was interrupted, and is counted.
    interrupted: bool,
    prices: PriceTable,
}

impl GuardrailLedger {
    pub fn new() -> Self {
        Self::with_prices(PriceTable::embedded())
    }

    fn with_prices(prices: PriceTable) -> Self {
        Self {
            limits: Limits::default(),
            turns_used: 0,
            main_cost_usd: Some(0.0),
            subagent_cost_usd: Some(0.0),
            unknown_pricing_model: None,
            interrupted: false,
            prices,
        }
    }

    pub fn set_initial_limits(&mut self, max_turns: Option<u64>, max_budget_usd: Option<f64>) {
        self.limits = Limits {
            max_turns,
            max_budget_usd,
        };
    }

    /// History: a `turn_duration` marker. An interrupted turn mostly has none; one that has is
    /// counted already.
    pub fn seed_turn_end(&mut self) {
        if !std::mem::take(&mut self.interrupted) {
            self.turns_used += 1;
        }
    }

    /// History: the record of an interruption.
    pub fn seed_interruption(&mut self) {
        if !std::mem::replace(&mut self.interrupted, true) {
            self.turns_used += 1;
        }
    }

    /// History: a prompt, so what follows is another turn's.
    pub fn seed_prompt(&mut self) {
        self.interrupted = false;
    }

    /// One message's usage, from history or live.
    pub fn record_usage(
        &mut self,
        main: bool,
        model: Option<&str>,
        usage: &Usage,
        logged_cost: Option<f64>,
    ) {
        let cost = self.prices.cost(model, usage, logged_cost);
        let slot = if main {
            &mut self.main_cost_usd
        } else {
            &mut self.subagent_cost_usd
        };
        *slot = slot.zip(cost).map(|(sum, c)| sum + c);
        if cost.is_none() && self.unknown_pricing_model.is_none() {
            self.unknown_pricing_model = Some(model.unwrap_or("<unknown>").to_string());
        }
    }

    /// Whether a turn or budget limit is already reached (e.g. used to avoid blocking `Stop`
    /// for structured output retries once a guardrail has been hit).
    pub fn limit_reached(&self) -> Option<GuardrailStop> {
        self.budget_reached().or_else(|| {
            self.limits
                .max_turns
                .is_some_and(|max| self.turns_used >= max)
                .then_some(GuardrailStop::MaxTurns)
        })
    }

    /// A `turn_end` is about to go out: the limit now reached, if any.
    pub fn record_turn_end(&mut self) -> Option<GuardrailStop> {
        self.turns_used += 1;
        self.limit_reached()
    }

    fn total_cost_usd(&self) -> Option<f64> {
        self.main_cost_usd
            .zip(self.subagent_cost_usd)
            .map(|(main, sub)| main + sub)
    }

    /// While it is, any running turn is aborted, whatever started it (queued input and task
    /// notifications start turns no command asked for).
    pub fn budget_reached(&self) -> Option<GuardrailStop> {
        let limit = self.limits.max_budget_usd?;
        match self.total_cost_usd() {
            None => Some(GuardrailStop::BudgetUnknownPricing),
            Some(cost) if round6(cost) >= limit => Some(GuardrailStop::MaxBudgetUsd),
            Some(_) => None,
        }
    }

    /// Whether input that costs a turn may go in. While one runs (`turn_active`), what is typed
    /// may become a turn of its own after it, so the running one counts as used.
    pub fn check_before_input(
        &self,
        turn_active: bool,
    ) -> std::result::Result<(), (&'static str, String)> {
        let reached = |msg| Err(("guardrail_reached", msg));
        if let (Some(_), Some(limit)) = (self.budget_reached(), self.limits.max_budget_usd) {
            return reached(match (self.total_cost_usd(), &self.unknown_pricing_model) {
                (Some(cost), _) => format!("已达到 Cost 上限：累计 ${cost:.6}，上限 ${limit}"),
                (None, model) => format!(
                    "设了 Cost 上限 ${limit}，但模型 {} 价格未知，无法核算",
                    model.as_deref().unwrap_or("<unknown>")
                ),
            });
        }
        if let Some(max) = self.limits.max_turns
            && self.turns_used + u64::from(turn_active) >= max
        {
            return reached(if self.turns_used < max {
                format!("正在进行的一轮是上限 {max} 轮里的最后一轮")
            } else {
                format!("已达到轮次上限：已用 {} 轮，上限 {max} 轮", self.turns_used)
            });
        }
        Ok(())
    }

    /// `set_limits`: the limits and the ledger after the change.
    pub fn set_limits(
        &mut self,
        max_turns: LimitUpdate<u64>,
        max_budget_usd: LimitUpdate<f64>,
    ) -> Value {
        max_turns.apply(&mut self.limits.max_turns);
        max_budget_usd.apply(&mut self.limits.max_budget_usd);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(max_turns: Option<u64>, max_budget_usd: Option<f64>) -> GuardrailLedger {
        let prices = PriceTable::from_litellm(
            r#"{"claude-test": {"input_cost_per_token": 0.001, "output_cost_per_token": 0.01}}"#,
        )
        .unwrap();
        let mut l = GuardrailLedger::with_prices(prices);
        l.set_initial_limits(max_turns, max_budget_usd);
        l
    }

    /// `output` tokens at $0.01 each.
    fn spend(l: &mut GuardrailLedger, main: bool, model: &str, output: f64) {
        let usage = Usage::from_tokens(0.0, output, 0.0, 0.0, 0.0, false);
        l.record_usage(main, Some(model), &usage, None);
    }

    fn status(l: &mut GuardrailLedger) -> Value {
        l.set_limits(LimitUpdate::Keep, LimitUpdate::Keep)
    }

    fn refused(l: &GuardrailLedger, turn_active: bool) -> bool {
        l.check_before_input(turn_active)
            .is_err_and(|(code, _)| code == "guardrail_reached")
    }

    #[test]
    fn the_last_turn_takes_no_more_input() {
        let mut l = ledger(Some(2), None);
        assert!(!refused(&l, false) && !refused(&l, true));
        assert_eq!(l.record_turn_end(), None);
        assert!(!refused(&l, false));
        assert!(refused(&l, true), "a steer could become a third turn");
        assert_eq!(l.record_turn_end(), Some(GuardrailStop::MaxTurns));
        assert!(refused(&l, false));

        l.set_limits(LimitUpdate::Set(3), LimitUpdate::Keep);
        assert!(!refused(&l, false));
    }

    #[test]
    fn a_reached_budget_holds_for_the_next_turn_until_raised() {
        let mut l = ledger(None, Some(0.5));
        spend(&mut l, true, "claude-test", 40.0);
        assert_eq!(l.budget_reached(), None);
        spend(&mut l, true, "claude-test", 10.0);
        assert_eq!(l.budget_reached(), Some(GuardrailStop::MaxBudgetUsd));
        // The next turn (queued input) spent nothing yet.
        assert_eq!(l.record_turn_end(), Some(GuardrailStop::MaxBudgetUsd));
        assert!(l.budget_reached().is_some());
        l.set_limits(LimitUpdate::Keep, LimitUpdate::Set(1.0));
        assert_eq!(l.budget_reached(), None);
    }

    #[test]
    fn a_budget_spent_in_small_parts_is_reached_too() {
        let mut l = ledger(None, Some(1.0));
        // Ten times $0.1 add up to 0.9999999999999999.
        for _ in 0..10 {
            assert_eq!(l.budget_reached(), None);
            spend(&mut l, true, "claude-test", 10.0);
        }
        assert_eq!(status(&mut l)["cost_usd"], 1.0);
        assert!(refused(&l, false));
    }

    #[test]
    fn subagents_count_after_the_turn_too() {
        let mut l = ledger(None, Some(1.0));
        spend(&mut l, true, "claude-test", 60.0);
        assert_eq!(l.record_turn_end(), None);
        spend(&mut l, false, "claude-test", 50.0);
        assert!(refused(&l, false));
        let s = status(&mut l);
        assert_eq!(s["cost_usd"], 1.1, "{s}");
        assert_eq!(s["main_cost_usd"], 0.6, "{s}");
        assert_eq!(s["subagent_cost_usd"], 0.5, "{s}");
    }

    #[test]
    fn an_unknown_price_is_not_free() {
        let mut l = ledger(None, None);
        spend(&mut l, true, "claude-mystery", 1.0);
        assert!(!refused(&l, false), "no budget: nothing to check");
        l.set_limits(LimitUpdate::Keep, LimitUpdate::Set(5.0));
        assert_eq!(
            l.budget_reached(),
            Some(GuardrailStop::BudgetUnknownPricing)
        );
        let (_, msg) = l.check_before_input(false).unwrap_err();
        assert!(msg.contains("claude-mystery"), "{msg}");
        let s = l.set_limits(LimitUpdate::Keep, LimitUpdate::Clear);
        assert!(s["cost_usd"].is_null(), "{s}");
        assert!(!refused(&l, false));
    }

    #[test]
    fn history_counts_interrupted_turns_once() {
        let mut l = ledger(None, None);
        l.seed_prompt();
        l.seed_turn_end();
        // Interrupted, no marker.
        l.seed_prompt();
        l.seed_interruption();
        // Interrupted, with one.
        l.seed_prompt();
        l.seed_interruption();
        l.seed_turn_end();
        l.seed_prompt();
        l.seed_turn_end();
        assert_eq!(status(&mut l)["turns_used"], 4);
    }
}
