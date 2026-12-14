use super::*;
use crate::domain::CompactSkipReason;
use std::time::{Duration, Instant};

fn tripped_state(failure_limit: u8) -> AutoCompactState {
    let mut state = AutoCompactState::default();
    state.record_failure(failure_limit, Instant::now());
    state
}

#[test]
fn breaker_trips_at_limit_and_blocks_before_cooldown_elapses() {
    let started = Instant::now();
    let mut state = AutoCompactState::default();
    state.record_failure(2, started);
    assert!(!state.circuit_broken);
    state.record_failure(2, started);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 1);
    assert!(!state.try_begin_attempt_at(started + Duration::from_secs(1)));
}

#[test]
fn breaker_allows_one_bounded_half_open_probe_after_cooldown() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    assert!(state.try_begin_attempt_at(probe_at));
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(!state.try_begin_attempt_at(probe_at));
}

#[test]
fn failed_half_open_probe_reopens_without_unbounded_retries() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    assert!(state.try_begin_attempt_at(probe_at));
    state.record_failure(1, probe_at);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(!state.try_begin_attempt_at(probe_at + AUTO_COMPACT_RECOVERY_COOLDOWN));
}

#[test]
fn successful_probe_resets_failures_and_probe_budget() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    assert!(state.try_begin_attempt_at(probe_at));
    state.record_success();
    assert!(!state.circuit_broken);
    assert_eq!(state.consecutive_failures, 0);
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(state.try_begin_attempt_at(probe_at));
}

#[test]
fn neutral_abort_returns_the_half_open_probe_budget() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    assert!(state.try_begin_attempt_at(probe_at));
    state.release_recovery_probe();
    assert_eq!(state.recovery_probes_remaining, 1);
    assert!(state.try_begin_attempt_at(probe_at));
}

#[test]
fn skip_reasons_classify_neutral_and_real_failures() {
    assert!(CompactSkipReason::Cancelled.is_neutral());
    assert!(CompactSkipReason::ResumeProtection.is_neutral());
    assert!(CompactSkipReason::RevisionConflict.is_neutral());
    assert!(CompactSkipReason::SummaryDecodeFailed.is_failure());
    assert!(CompactSkipReason::BudgetConvergenceFailed.is_failure());
    assert!(CompactSkipReason::SemanticValidationFailed.is_failure());
    assert!(!CompactSkipReason::SummaryDecodeFailed.is_neutral());
}
