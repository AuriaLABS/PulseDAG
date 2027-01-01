//! Unactivated v3 subsecond difficulty arithmetic.
//!
//! This is a consensus-design building block, NOT a mining/P2P activation.
//! V1/v2 headers encode Unix seconds. Future v3 consensus must first freeze a
//! distinct versioned header with nanosecond timestamps and apply this same
//! policy in templates, mined and P2P admission, replay, and persistence.
//! Never feed v1/v2 second timestamps into this nanosecond-only API.

use crate::{
    monetary_v3::PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3,
    pow::{bits_from_target, target_from_bits},
    retarget::{
        consensus_min_target, consensus_pow_limit_target,
        consensus_target_multiplier_bps_from_work_multiplier, scale_target_ratio,
    },
};

pub const PRODUCTION_V3_RETARGET_WINDOW: usize = 20;
pub const PRODUCTION_V3_MAX_FUTURE_DRIFT_NS: u64 = PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3 * 2;
const BASIS_POINTS: u64 = 10_000;
pub(crate) const DEADBAND_BPS: u64 = 800;
pub(crate) const MIN_WORK_MULTIPLIER_BPS: u64 = 8_000;
pub(crate) const MAX_WORK_MULTIPLIER_BPS: u64 = 12_500;
const DAMPING_DIVISOR: i128 = 2;
/// The D=8 of the PulseHash rules.
#[cfg(any(test, feature = "pulsehash-study"))]
pub(crate) const PULSEHASH_DAMPING_DIVISOR: i128 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V3RetargetSample {
    /// Unix time in nanoseconds, not the v1/v2 BlockHeader timestamp in seconds.
    pub timestamp_ns: u64,
    /// Canonical compact target bits for the observed block.
    pub bits: u32,
}

/// A sample with the derived blue score of its block.
#[cfg(any(test, feature = "pulsehash-study"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V3BlueRetargetSample {
    pub sample: V3RetargetSample,
    pub blue_score: u64,
}

#[cfg(any(test, feature = "pulsehash-study"))]
impl From<&crate::header_v3::BlockHeaderV3> for V3BlueRetargetSample {
    /// The committed score must already be checked.
    fn from(header: &crate::header_v3::BlockHeaderV3) -> Self {
        Self {
            sample: V3RetargetSample {
                timestamp_ns: header.timestamp_ns,
                bits: header.difficulty,
            },
            blue_score: header.blue_score,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V3RetargetDecision {
    pub expected_bits: u32,
    pub observed_intervals: usize,
    pub average_interval_ns: u64,
    pub work_multiplier_bps: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum V3SubsecondConsensusError {
    #[error("v3 retarget requires at least one parent-chain sample")]
    EmptyWindow,
    #[error("v3 retarget window exceeds the frozen limit of 20 samples")]
    WindowTooLarge,
    #[error("v3 nanosecond timestamp must be non-zero")]
    ZeroTimestamp,
    #[error("v3 parent-chain timestamps must be strictly decreasing newest-first")]
    NonMonotonicWindow,
    #[error("v3 parent-chain blue scores must be strictly decreasing newest-first")]
    NonMonotonicScore,
    #[error("v3 candidate timestamp must be strictly newer than its newest parent")]
    StaleCandidateTimestamp,
    #[error("v3 timestamp arithmetic overflows u64 nanoseconds")]
    TimestampOverflow,
    #[error("v3 candidate timestamp exceeds the frozen future-drift limit")]
    FutureTimestamp,
}

/// The D=8 rule of a bounded study. Only the K=32 settlement chain counts blue blocks; the
/// older studies keep the rule that their identities commit to.
#[cfg(any(test, feature = "pulsehash-study"))]
pub(crate) fn expected_difficulty_for_d8_study_ns(
    chain_id: &str,
    newest_first: &[V3BlueRetargetSample],
) -> Result<V3RetargetDecision, V3SubsecondConsensusError> {
    if chain_id == crate::pow_v3::K32_SETTLEMENT_CHAIN {
        return expected_difficulty_for_pulsehash_d8_blue_window_ns(newest_first);
    }
    let samples: Vec<_> = newest_first.iter().map(|blue| blue.sample).collect();
    expected_difficulty_for_pulsehash_d8_window_ns(&samples)
}

fn retarget_work_multiplier_bps(average_interval_ns: u64, divisor: i128) -> u64 {
    // The nonzero average is checked in the caller. u128 intermediate keeps
    // every u64 nanosecond input deterministic without saturating products.
    let raw = u128::from(PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3) * u128::from(BASIS_POINTS)
        / u128::from(average_interval_ns.max(1));
    let lower = u128::from(BASIS_POINTS - DEADBAND_BPS);
    let upper = u128::from(BASIS_POINTS + DEADBAND_BPS);
    if (lower..=upper).contains(&raw) {
        return BASIS_POINTS;
    }
    let damped = i128::from(BASIS_POINTS) + ((raw as i128 - i128::from(BASIS_POINTS)) / divisor);
    (damped as u64).clamp(MIN_WORK_MULTIPLIER_BPS, MAX_WORK_MULTIPLIER_BPS)
}

// Apply ceiling division only when making PoW easier. The existing shared
// scale_target_ratio() floors its result (and must remain unchanged for v1/v2).
// At the minimum compact target of 1, floor(1 * 12_500 / 10_000) == 1
// forever; round-up instead allows the difficulty to recover under slow blocks.
//
// Compute the exact division remainder using 32-byte modular reduction, so we
// never need a 256-bit intermediate or a floating-point conversion. Numerator
// and denominator are frozen v3 basis-point multipliers (< 2^16).
fn scale_target_ratio_ceil_v3(
    target: &crate::pow::PowTarget,
    numerator: u64,
    denominator: u64,
) -> (crate::pow::PowTarget, bool) {
    let (mut quotient, mut overflow) = scale_target_ratio(target, numerator, denominator);
    let modulus = u128::from(denominator);
    let target_remainder = target.iter().fold(0u128, |remainder, byte| {
        (remainder * 256 + u128::from(*byte)) % modulus
    });
    if (target_remainder * u128::from(numerator)) % modulus != 0 {
        for byte in quotient.iter_mut().rev() {
            let (next, carry) = byte.overflowing_add(1);
            *byte = next;
            if !carry {
                return (quotient, overflow);
            }
        }
        overflow = true;
    }
    (quotient, overflow)
}

/// Determine compact PoW bits from a newest-first v3 parent-chain window.
///
/// This function has no access to ChainState, protocol activation or wall time:
/// the caller must supply a verified, selected-parent-scoped, versioned
/// nanosecond sample. It does not enable v3 startup or acceptance.
pub fn expected_difficulty_for_v3_window_ns(
    newest_first: &[V3RetargetSample],
) -> Result<V3RetargetDecision, V3SubsecondConsensusError> {
    expected_difficulty_with_divisor(newest_first, DAMPING_DIVISOR, None)
}

/// Derive the PulseHash study target from an independently verified v3
/// selected-parent window using the fixed D=8 rule.
#[cfg(any(test, feature = "pulsehash-study"))]
pub fn expected_difficulty_for_pulsehash_d8_window_ns(
    newest_first: &[V3RetargetSample],
) -> Result<V3RetargetDecision, V3SubsecondConsensusError> {
    expected_difficulty_with_divisor(newest_first, PULSEHASH_DAMPING_DIVISOR, None)
}

/// The D=8 rule of the GD-08 index and the K=32 settlement study. The mean is the time for each blue
/// block, and not for each selected one, so that blocks found in parallel count and
/// issuance keeps to its schedule. Without merges both rules agree.
/// See `docs/GD08_BLOCK_RATE.md`.
#[cfg(any(test, feature = "pulsehash-study"))]
pub fn expected_difficulty_for_pulsehash_d8_blue_window_ns(
    newest_first: &[V3BlueRetargetSample],
) -> Result<V3RetargetDecision, V3SubsecondConsensusError> {
    if newest_first
        .windows(2)
        .any(|pair| pair[0].blue_score <= pair[1].blue_score)
    {
        return Err(V3SubsecondConsensusError::NonMonotonicScore);
    }
    let gained = match newest_first {
        [newest, .., oldest] => Some(newest.blue_score - oldest.blue_score),
        _ => None,
    };
    let samples: Vec<_> = newest_first.iter().map(|blue| blue.sample).collect();
    expected_difficulty_with_divisor(&samples, PULSEHASH_DAMPING_DIVISOR, gained)
}

fn expected_difficulty_with_divisor(
    newest_first: &[V3RetargetSample],
    divisor: i128,
    blocks: Option<u64>,
) -> Result<V3RetargetDecision, V3SubsecondConsensusError> {
    if newest_first.is_empty() {
        return Err(V3SubsecondConsensusError::EmptyWindow);
    }
    if newest_first.len() > PRODUCTION_V3_RETARGET_WINDOW {
        return Err(V3SubsecondConsensusError::WindowTooLarge);
    }
    if newest_first.iter().any(|sample| sample.timestamp_ns == 0) {
        return Err(V3SubsecondConsensusError::ZeroTimestamp);
    }
    let mut total_interval_ns: u128 = 0;
    for pair in newest_first.windows(2) {
        let delta_ns = pair[0]
            .timestamp_ns
            .checked_sub(pair[1].timestamp_ns)
            .filter(|delta| *delta > 0)
            .ok_or(V3SubsecondConsensusError::NonMonotonicWindow)?;
        total_interval_ns += u128::from(delta_ns);
    }
    let intervals = newest_first.len() - 1;
    let average_interval_ns = if intervals == 0 {
        PRODUCTION_CADENCE_TARGET_INTERVAL_NS_V3
    } else {
        // The average is bounded by a single u64 timestamp difference, even
        // when summing up to 19 differences in a u128 accumulator.
        (total_interval_ns / u128::from(blocks.unwrap_or(intervals as u64))) as u64
    };
    let work_multiplier_bps = retarget_work_multiplier_bps(average_interval_ns, divisor);
    let current_target = target_from_bits(newest_first[0].bits);
    let pow_limit = consensus_pow_limit_target();
    let min_target = consensus_min_target();
    let bounded_current = current_target.clamp(min_target, pow_limit);
    let target_multiplier_bps =
        consensus_target_multiplier_bps_from_work_multiplier(work_multiplier_bps);
    let (scaled, overflow) = if target_multiplier_bps > BASIS_POINTS {
        scale_target_ratio_ceil_v3(&bounded_current, target_multiplier_bps, BASIS_POINTS)
    } else {
        scale_target_ratio(&bounded_current, target_multiplier_bps, BASIS_POINTS)
    };
    let bounded_target = if overflow || scaled > pow_limit {
        pow_limit
    } else if scaled < min_target {
        min_target
    } else {
        scaled
    };
    Ok(V3RetargetDecision {
        expected_bits: bits_from_target(&bounded_target),
        observed_intervals: intervals,
        average_interval_ns,
        work_multiplier_bps,
    })
}

/// Pure candidate timestamp check in explicitly versioned Unix nanoseconds.
///
/// Future consensus must call this from all acceptance paths and use the same
/// timestamp units in its header hash and PoW commitments. Until then the
/// pre-storage startup gate for monetary_v3 must remain enabled.
pub fn validate_candidate_timestamp_v3_ns(
    timestamp_ns: u64,
    newest_parent_timestamp_ns: u64,
    now_ns: u64,
) -> Result<(), V3SubsecondConsensusError> {
    if timestamp_ns == 0 || newest_parent_timestamp_ns == 0 || now_ns == 0 {
        return Err(V3SubsecondConsensusError::ZeroTimestamp);
    }
    if timestamp_ns <= newest_parent_timestamp_ns {
        return Err(V3SubsecondConsensusError::StaleCandidateTimestamp);
    }
    let upper = now_ns
        .checked_add(PRODUCTION_V3_MAX_FUTURE_DRIFT_NS)
        .ok_or(V3SubsecondConsensusError::TimestampOverflow)?;
    if timestamp_ns > upper {
        return Err(V3SubsecondConsensusError::FutureTimestamp);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retarget::CONSENSUS_POW_LIMIT_BITS;

    const BASE: u64 = 1_800_000_000_000_000_000;
    const FIXED_BITS: u32 = 0x1e0f_ffff;

    fn sample(timestamp_ns: u64) -> V3RetargetSample {
        V3RetargetSample {
            timestamp_ns,
            bits: FIXED_BITS,
        }
    }

    #[test]
    fn stable_five_hundred_milliseconds_preserves_compact_bits() {
        let decision = expected_difficulty_for_v3_window_ns(&[
            sample(BASE + 1_000_000_000),
            sample(BASE + 500_000_000),
            sample(BASE),
        ])
        .unwrap();
        assert_eq!(decision.observed_intervals, 2);
        assert_eq!(decision.average_interval_ns, 500_000_000);
        assert_eq!(decision.work_multiplier_bps, BASIS_POINTS);
        assert_eq!(decision.expected_bits, FIXED_BITS);
    }

    #[test]
    fn twice_as_fast_hardens_and_twice_as_slow_relaxes_work() {
        let fast = expected_difficulty_for_v3_window_ns(&[
            sample(BASE + 500_000_000),
            sample(BASE + 250_000_000),
            sample(BASE),
        ])
        .unwrap();
        let slow = expected_difficulty_for_v3_window_ns(&[
            sample(BASE + 2_000_000_000),
            sample(BASE + 1_000_000_000),
            sample(BASE),
        ])
        .unwrap();
        let original_target = target_from_bits(FIXED_BITS);
        assert_eq!(fast.average_interval_ns, 250_000_000);
        assert_eq!(slow.average_interval_ns, 1_000_000_000);
        assert_eq!(fast.work_multiplier_bps, MAX_WORK_MULTIPLIER_BPS);
        assert_eq!(slow.work_multiplier_bps, MIN_WORK_MULTIPLIER_BPS);
        assert!(target_from_bits(fast.expected_bits) < original_target);
        assert!(target_from_bits(slow.expected_bits) > original_target);
    }

    #[test]
    fn minimum_target_can_relax_after_slow_blocks() {
        let minimum_bits = crate::retarget::CONSENSUS_MIN_TARGET_BITS;
        let minimum_target = target_from_bits(minimum_bits);
        assert_eq!(minimum_target[31], 1);
        let slow_samples = [
            V3RetargetSample {
                timestamp_ns: BASE + 2_000_000_000,
                bits: minimum_bits,
            },
            V3RetargetSample {
                timestamp_ns: BASE + 1_000_000_000,
                bits: minimum_bits,
            },
            V3RetargetSample {
                timestamp_ns: BASE,
                bits: minimum_bits,
            },
        ];
        let relaxed = expected_difficulty_for_v3_window_ns(&slow_samples).unwrap();
        assert_eq!(relaxed.work_multiplier_bps, MIN_WORK_MULTIPLIER_BPS);
        assert_eq!(
            target_from_bits(relaxed.expected_bits)[31],
            2,
            "ceiling division must escape the compact minimum target",
        );
        let next_samples = [
            V3RetargetSample {
                bits: relaxed.expected_bits,
                ..slow_samples[0]
            },
            slow_samples[1],
            slow_samples[2],
        ];
        let relaxed_again = expected_difficulty_for_v3_window_ns(&next_samples).unwrap();
        assert!(
            target_from_bits(relaxed_again.expected_bits) > target_from_bits(relaxed.expected_bits),
            "slow-block recovery must continue rather than stall near the minimum",
        );
        // Fast blocks from the minimum must not relax difficulty.
        let fast = expected_difficulty_for_v3_window_ns(&[
            V3RetargetSample {
                timestamp_ns: BASE + 500_000_000,
                bits: minimum_bits,
            },
            V3RetargetSample {
                timestamp_ns: BASE + 250_000_000,
                bits: minimum_bits,
            },
            V3RetargetSample {
                timestamp_ns: BASE,
                bits: minimum_bits,
            },
        ])
        .unwrap();
        assert_eq!(fast.expected_bits, minimum_bits);
    }

    #[test]
    fn two_blocks_in_one_second_keep_subsecond_signal() {
        let decision = expected_difficulty_for_v3_window_ns(&[
            sample(BASE + 850_000_000),
            sample(BASE + 600_000_000),
            sample(BASE + 100_000_000),
        ])
        .unwrap();
        assert_eq!(decision.average_interval_ns, 375_000_000);
        assert!(decision.work_multiplier_bps > BASIS_POINTS);
        assert_eq!(
            expected_difficulty_for_v3_window_ns(&[
                sample(BASE + 850_000_000),
                sample(BASE + 600_000_000),
                sample(BASE + 100_000_000)
            ])
            .unwrap(),
            decision
        );
    }

    #[test]
    fn crossing_unix_second_boundary_preserves_exact_500ms() {
        let decision = expected_difficulty_for_v3_window_ns(&[
            sample(BASE + 1_250_000_000),
            sample(BASE + 750_000_000),
            sample(BASE + 250_000_000),
        ])
        .unwrap();
        assert_eq!(decision.average_interval_ns, 500_000_000);
        assert_eq!(decision.work_multiplier_bps, BASIS_POINTS);
    }

    #[test]
    fn first_sample_uses_frozen_cadence_not_legacy_sixty_seconds() {
        let initial = expected_difficulty_for_v3_window_ns(&[V3RetargetSample {
            timestamp_ns: BASE,
            bits: CONSENSUS_POW_LIMIT_BITS,
        }])
        .unwrap();
        assert_eq!(initial.observed_intervals, 0);
        assert_eq!(initial.average_interval_ns, 500_000_000);
        assert_eq!(initial.expected_bits, CONSENSUS_POW_LIMIT_BITS);
        assert_eq!(crate::retarget::CONSENSUS_TARGET_BLOCK_INTERVAL_SECS, 60);
    }

    #[test]
    fn invalid_windows_fail_without_silent_saturation() {
        assert_eq!(
            expected_difficulty_for_v3_window_ns(&[]),
            Err(V3SubsecondConsensusError::EmptyWindow)
        );
        assert_eq!(
            expected_difficulty_for_v3_window_ns(&[sample(BASE), sample(BASE)]),
            Err(V3SubsecondConsensusError::NonMonotonicWindow)
        );
        assert_eq!(
            expected_difficulty_for_v3_window_ns(&[sample(BASE), sample(BASE + 1)]),
            Err(V3SubsecondConsensusError::NonMonotonicWindow)
        );
        assert_eq!(
            expected_difficulty_for_v3_window_ns(&[sample(0)]),
            Err(V3SubsecondConsensusError::ZeroTimestamp)
        );
        assert_eq!(
            expected_difficulty_for_v3_window_ns(&vec![
                sample(BASE);
                PRODUCTION_V3_RETARGET_WINDOW + 1
            ]),
            Err(V3SubsecondConsensusError::WindowTooLarge)
        );
    }

    #[test]
    fn future_drift_and_strict_parent_order_are_fail_closed() {
        assert!(validate_candidate_timestamp_v3_ns(BASE + 500_000_000, BASE, BASE).is_ok());
        assert_eq!(
            validate_candidate_timestamp_v3_ns(BASE, BASE, BASE),
            Err(V3SubsecondConsensusError::StaleCandidateTimestamp)
        );
        assert_eq!(
            validate_candidate_timestamp_v3_ns(BASE + 1_000_000_001, BASE, BASE),
            Err(V3SubsecondConsensusError::FutureTimestamp)
        );
        assert_eq!(
            validate_candidate_timestamp_v3_ns(u64::MAX, BASE, u64::MAX),
            Err(V3SubsecondConsensusError::TimestampOverflow)
        );
    }

    /// Vectors written by `scripts/pulsehash_d8_blue.py` from the text of the rules.
    #[test]
    fn counting_blue_blocks_matches_the_independent_vectors() {
        use sha2::{Digest, Sha256};

        let read = include_str!("../../../docs/fixtures/pulsehash_v1_1_blue_retarget_d8.json");
        let fixture: serde_json::Value = serde_json::from_str(read).unwrap();
        let rules = include_str!("../../../docs/fixtures/pulsehash_v1_1_work_profile_d8_blue.txt");
        assert_eq!(
            fixture["work_rules_sha256"],
            hex::encode(Sha256::digest(rules.replace("\r\n", "\n")))
        );
        let bits = |value: &serde_json::Value| {
            u32::from_str_radix(value.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
        };
        let (mut same, mut different) = (0, 0);
        for row in fixture["rows"].as_array().unwrap() {
            let mut window: Vec<_> = row["samples"]
                .as_array()
                .unwrap()
                .iter()
                .map(|blue| V3BlueRetargetSample {
                    sample: V3RetargetSample {
                        timestamp_ns: blue["timestamp_ns"].as_str().unwrap().parse().unwrap(),
                        bits: bits(&blue["bits"]),
                    },
                    blue_score: blue["blue_score"].as_u64().unwrap(),
                })
                .collect();
            let decision = expected_difficulty_for_pulsehash_d8_blue_window_ns(&window).unwrap();
            assert_eq!(decision.average_interval_ns, row["mean_ns"], "{row}");
            assert_eq!(decision.work_multiplier_bps, row["multiplier_bps"], "{row}");
            assert_eq!(decision.expected_bits, bits(&row["next_bits"]), "{row}");
            // Without merges it is the former rule.
            let plain: Vec<_> = window.iter().map(|blue| blue.sample).collect();
            let old = expected_difficulty_for_pulsehash_d8_window_ns(&plain).unwrap();
            if window[0].blue_score - window[window.len() - 1].blue_score == window.len() as u64 - 1
            {
                assert_eq!(old, decision);
                same += 1;
            } else {
                different += usize::from(old != decision);
            }
            if window.len() > 1 {
                window[0].blue_score = window[1].blue_score;
                assert_eq!(
                    expected_difficulty_for_pulsehash_d8_blue_window_ns(&window),
                    Err(V3SubsecondConsensusError::NonMonotonicScore)
                );
            }
        }
        assert!(same >= 2 && different >= 40, "{same} {different}");
    }
}
