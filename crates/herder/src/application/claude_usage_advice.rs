//! An advisory comparison of a cached continuation, a brief, and an eligible
//! smaller model. Whether to act on the advice belongs to the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advice {
    Continue,
    FreshBrief,
    FileItem,
    SmallerModel,
}

#[derive(Clone, Copy)]
pub struct ContextPrices {
    /// USD per million prompt-cache tokens charged on a cold write.
    pub write: f64,
    /// USD per million prompt-cache tokens charged on a warm read.
    pub read: f64,
}

#[derive(Clone, Copy)]
pub struct Plan {
    pub context_tokens: Option<u64>,
    pub idle_ms: Option<i64>,
    /// None means no known cache expiry.
    pub cooling_ms: Option<i64>,
    pub context_limit: Option<u64>,
    /// Additional room needed by the step, including its answer.
    pub step_tokens: u64,
    /// Estimated size of a fresh brief including its initial context.
    pub brief_tokens: Option<f64>,
    pub prices: Option<ContextPrices>,
    /// Maximum fresh-to-continuation cost ratio, supplied by the caller.
    pub fresh_max_fraction: f64,
    /// Comparable context cost for a smaller model already considered
    /// sufficient for this step, or None if eligibility is unknown.
    pub smaller_quote_usd: Option<f64>,
    pub max_step_usd: Option<f64>,
    pub can_file: bool,
}

#[derive(Debug, PartialEq)]
pub struct Estimate {
    pub advice: Advice,
    pub continue_usd: Option<f64>,
    pub fresh_usd: Option<f64>,
}

pub fn advise(plan: Plan) -> Estimate {
    use Advice::*;
    let cold = plan
        .idle_ms
        .zip(plan.cooling_ms)
        .is_some_and(|(idle, threshold)| idle >= threshold);
    let known = |n: f64| n.is_finite() && n >= 0.;
    let rates = plan.prices.filter(|p| known(p.write) && known(p.read));
    let context = plan.context_tokens;
    let brief = plan.brief_tokens.filter(|&n| known(n));
    let continue_usd = context
        .zip(plan.idle_ms)
        .zip(rates)
        .map(|((n, _), p)| n as f64 * if cold { p.write } else { p.read } / 1e6)
        .filter(|&n| known(n));
    let fresh_usd = brief
        .zip(rates)
        .map(|(n, p)| n * p.write / 1e6)
        .filter(|&n| known(n));
    let near_full = context
        .zip(plan.context_limit)
        .is_some_and(|(n, limit)| n.saturating_add(plan.step_tokens) > limit);
    let brief_fits = brief.is_some_and(|n| {
        plan.context_limit
            .is_none_or(|limit| n + plan.step_tokens as f64 <= limit as f64)
    });
    let cheaper = continue_usd
        .zip(fresh_usd)
        .is_some_and(|(old, new)| new < old * plan.fresh_max_fraction);
    let fresh = brief_fits && (context.is_none() || near_full || cheaper);
    let current = if fresh { fresh_usd } else { continue_usd };
    let smaller = plan
        .smaller_quote_usd
        .filter(|&n| known(n))
        .zip(current)
        .is_some_and(|(small, current)| small < current);
    let selected = if smaller {
        plan.smaller_quote_usd
    } else {
        current
    };
    let over_budget = selected
        .zip(plan.max_step_usd.filter(|&n| known(n)))
        .is_some_and(|(price, limit)| price > limit);
    let advice = if plan.can_file && over_budget {
        FileItem
    } else if smaller {
        SmallerModel
    } else if fresh {
        FreshBrief
    } else {
        Continue
    };
    Estimate {
        advice,
        continue_usd,
        fresh_usd,
    }
}

#[cfg(test)]
mod tests;
