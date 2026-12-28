//! Accounting of the selected-sync rounds that final quiescence starts.
//!
//! The canonical sync state stays "recovering" while any final-quiescence
//! family has more rounds started than settled. A round that nobody settles
//! therefore keeps a healthy, caught-up node out of readiness until it is
//! restarted. So a selected-sync round exists only while a tracked block
//! request backs it: one per requested tip, settled when the request ends,
//! whichever path delivers, rejects, expires or abandons the block.

use std::collections::HashSet;

use pulsedag_rpc::api::NodeRuntimeStats;

pub fn final_quiescence_reconcile_pending(total: u64, success: u64, blocked: u64) -> bool {
    total > success.saturating_add(blocked)
}

#[derive(Debug, Default)]
pub struct SelectedSyncRounds {
    open: HashSet<String>,
}

impl SelectedSyncRounds {
    /// A tracked block request for `tip` was issued. A repeated request for the
    /// same tip belongs to the round already open.
    pub fn request_sent(&mut self, rt: &mut NodeRuntimeStats, tip: &str) {
        if self.open.insert(tip.to_string()) {
            start(rt);
        }
    }

    /// The round of `tip` ended with its block applied or not. Does nothing for a
    /// block that no round asked for.
    pub fn settle(&mut self, rt: &mut NodeRuntimeStats, tip: &str, applied: bool) {
        if !self.open.remove(tip) {
            return;
        }
        if applied {
            rt.final_quiescence_selected_sync_success_total = rt
                .final_quiescence_selected_sync_success_total
                .saturating_add(1);
        } else {
            block(rt);
        }
    }

    /// Tips whose round is open but whose request is no longer in flight.
    pub fn ended(&self, in_flight: impl Fn(&str) -> bool) -> Vec<String> {
        self.open
            .iter()
            .filter(|tip| !in_flight(tip))
            .cloned()
            .collect()
    }

    /// The tip is left to an ongoing selected-segment recovery. Nothing is requested
    /// here, so no round starts: that recovery never settles these rounds, and its own
    /// session and requests already keep the node out of readiness.
    pub fn deferred_to_selected_segment(&self, rt: &mut NodeRuntimeStats) {
        rt.final_quiescence_selected_sync_blocked_reason =
            Some("selected_locator_priority".to_string());
    }

    /// `tip` was not requested. Counted as a blocked attempt, unless a request
    /// for it is already in flight and will settle its own round.
    pub fn request_suppressed(&self, rt: &mut NodeRuntimeStats, tip: &str) {
        if !self.open.contains(tip) {
            attempt_failed(rt);
        }
    }
}

/// An attempt that ended before any block was requested.
pub fn attempt_failed(rt: &mut NodeRuntimeStats) {
    start(rt);
    block(rt);
}

fn start(rt: &mut NodeRuntimeStats) {
    rt.final_quiescence_selected_sync_total =
        rt.final_quiescence_selected_sync_total.saturating_add(1);
}

fn block(rt: &mut NodeRuntimeStats) {
    rt.final_quiescence_selected_sync_blocked_total = rt
        .final_quiescence_selected_sync_blocked_total
        .saturating_add(1);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected_pending(rt: &NodeRuntimeStats) -> bool {
        final_quiescence_reconcile_pending(
            rt.final_quiescence_selected_sync_total,
            rt.final_quiescence_selected_sync_success_total,
            rt.final_quiescence_selected_sync_blocked_total,
        )
    }

    /// The five-node partition rehearsal of 2026-12-28: a header request was unanswered
    /// when repeated tips arrived. The selected segment then caught up, but each deferred
    /// tip had started a round nobody settled, and the node never became ready again.
    #[test]
    fn tips_deferred_to_the_selected_segment_start_no_round() {
        let (mut rt, mut rounds) = (NodeRuntimeStats::default(), SelectedSyncRounds::default());
        for _ in 0..12 {
            rounds.deferred_to_selected_segment(&mut rt);
        }
        assert!(!selected_pending(&rt));
        assert_eq!(rt.final_quiescence_selected_sync_total, 0);
        assert_eq!(rt.final_quiescence_selected_sync_blocked_total, 0);
        // A later tip that is really requested still holds readiness.
        rounds.request_sent(&mut rt, "requested");
        assert!(selected_pending(&rt));
    }

    #[test]
    fn a_requested_tip_holds_one_round_until_it_settles_once() {
        for applied in [true, false] {
            let (mut rt, mut rounds) = (NodeRuntimeStats::default(), SelectedSyncRounds::default());
            rounds.request_sent(&mut rt, "a");
            rounds.request_sent(&mut rt, "a");
            // A duplicate announcement while the request is in flight.
            rounds.request_suppressed(&mut rt, "a");
            assert_eq!(rt.final_quiescence_selected_sync_total, 1);
            assert!(selected_pending(&rt));

            rounds.settle(&mut rt, "unrelated", true);
            assert!(selected_pending(&rt));
            rounds.settle(&mut rt, "a", applied);
            rounds.settle(&mut rt, "a", true);
            assert!(!selected_pending(&rt));
            assert_eq!(
                (
                    rt.final_quiescence_selected_sync_success_total,
                    rt.final_quiescence_selected_sync_blocked_total
                ),
                if applied { (1, 0) } else { (0, 1) }
            );
        }
    }

    #[test]
    fn rounds_whose_request_ended_are_found_and_failures_stay_balanced() {
        let (mut rt, mut rounds) = (NodeRuntimeStats::default(), SelectedSyncRounds::default());
        rounds.request_sent(&mut rt, "expired");
        rounds.request_sent(&mut rt, "in-flight");
        rounds.request_suppressed(&mut rt, "rate-limited");
        attempt_failed(&mut rt);
        assert!(selected_pending(&rt));
        for tip in rounds.ended(|tip| tip == "in-flight") {
            assert_eq!(tip, "expired");
            rounds.settle(&mut rt, &tip, false);
        }
        assert!(selected_pending(&rt));
        rounds.settle(&mut rt, "in-flight", true);
        assert!(!selected_pending(&rt));
        // Never more settled than started: a surplus would hide a later round.
        assert_eq!(
            rt.final_quiescence_selected_sync_total,
            rt.final_quiescence_selected_sync_success_total
                + rt.final_quiescence_selected_sync_blocked_total
        );
    }
}
