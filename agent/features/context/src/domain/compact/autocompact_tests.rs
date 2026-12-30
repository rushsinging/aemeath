use super::*;
use crate::domain::CompactSkipReason;
use std::time::{Duration, Instant};

fn tripped_state(failure_limit: u8) -> AutoCompactState {
    let mut state = AutoCompactState::default();
    let now = Instant::now();
    let attempt = state
        .try_begin_attempt_at(now)
        .expect("plain attempt admitted before trip");
    state.record_failure(failure_limit, now, attempt);
    state
}

#[test]
fn breaker_trips_at_limit_and_blocks_before_cooldown_elapses() {
    let started = Instant::now();
    let mut state = AutoCompactState::default();
    let first = state
        .try_begin_attempt_at(started)
        .expect("first attempt admitted");
    state.record_failure(2, started, first);
    assert!(!state.circuit_broken);
    let second = state
        .try_begin_attempt_at(started)
        .expect("second attempt admitted");
    state.record_failure(2, started, second);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 1);
    assert!(state
        .try_begin_attempt_at(started + Duration::from_secs(1))
        .is_none());
}

#[test]
fn breaker_allows_one_bounded_half_open_probe_after_cooldown() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    assert!(state.try_begin_attempt_at(probe_at).is_some());
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(state.try_begin_attempt_at(probe_at).is_none());
}

#[test]
fn failed_half_open_probe_reopens_without_unbounded_retries() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    let probe = state
        .try_begin_attempt_at(probe_at)
        .expect("half-open probe admitted");
    state.record_failure(1, probe_at, probe);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(state
        .try_begin_attempt_at(probe_at + AUTO_COMPACT_RECOVERY_COOLDOWN)
        .is_none());
}

#[test]
fn successful_probe_resets_failures_and_probe_budget() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    let probe = state
        .try_begin_attempt_at(probe_at)
        .expect("half-open probe admitted");
    state.record_success_for(probe);
    assert!(!state.circuit_broken);
    assert_eq!(state.consecutive_failures, 0);
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(state.try_begin_attempt_at(probe_at).is_some());
}

#[test]
fn neutral_abort_returns_the_half_open_probe_budget() {
    let mut state = tripped_state(1);
    let probe_at = Instant::now() + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    let probe = state
        .try_begin_attempt_at(probe_at)
        .expect("half-open probe admitted");
    state.release_recovery_probe(probe);
    assert_eq!(state.recovery_probes_remaining, 1);
    assert!(state.try_begin_attempt_at(probe_at).is_some());
}

#[test]
fn concurrent_plain_failure_after_trip_does_not_consume_recovery_probe() {
    let started = Instant::now();
    let mut state = AutoCompactState::default();
    // 两次同会话请求均在熔断前获准进入生成。
    let first = state
        .try_begin_attempt_at(started)
        .expect("first plain attempt admitted");
    let second = state
        .try_begin_attempt_at(started)
        .expect("second plain attempt admitted");
    // 第一次失败触发熔断（失败上限=1）。
    state.record_failure(1, started, first);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 1);
    // 第二次是熔断前已获准请求的普通失败，不得当成半开探测失败。
    state.record_failure(1, started + Duration::from_secs(1), second);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 1);
    // 冷却后仍须有一次恢复探测。
    let probe_at = started + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1);
    let probe = state
        .try_begin_attempt_at(probe_at)
        .expect("recovery probe admitted");
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(state.try_begin_attempt_at(probe_at).is_none());
    // 真正的半开探测失败仍消耗并重新打开断路器。
    let probe_failed_at = probe_at + Duration::from_secs(1);
    state.record_failure(1, probe_failed_at, probe);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(state
        .try_begin_attempt_at(probe_failed_at + AUTO_COMPACT_RECOVERY_COOLDOWN)
        .is_none());
}

#[test]
fn late_plain_failure_after_a_success_and_a_new_trip_keeps_the_new_probe() {
    let started = Instant::now();
    let mut state = AutoCompactState::default();
    let old_plain = state
        .try_begin_attempt_at(started)
        .expect("plain attempt admitted before success");
    // 另一次手动提交成功。此前普通请求的身份不会因重置而变成探测。
    state.record_success();
    let trip_attempt = state
        .try_begin_attempt_at(started)
        .expect("attempt admitted before new trip");
    state.record_failure(1, started, trip_attempt);
    state.record_failure(1, started + Duration::from_secs(1), old_plain);
    assert_eq!(state.recovery_probes_remaining, 1);
    assert!(state
        .try_begin_attempt_at(started + AUTO_COMPACT_RECOVERY_COOLDOWN)
        .is_some());
}

#[test]
fn late_half_open_probe_failure_after_success_and_new_trip_keeps_new_probe_budget() {
    let now = Instant::now();
    let mut state = AutoCompactState::default();
    let first = state
        .try_begin_attempt_at(now)
        .expect("plain attempt admitted");
    state.record_failure(1, now, first);
    let probe_at = now + AUTO_COMPACT_RECOVERY_COOLDOWN;
    let old_probe = state
        .try_begin_attempt_at(probe_at)
        .expect("old half-open probe admitted");
    // 旧半开探测仍在进行时，另一次提交成功复位并再次触发熔断。
    state.record_success();
    let second = state
        .try_begin_attempt_at(now)
        .expect("plain attempt admitted before new trip");
    state.record_failure(1, now, second);
    assert_eq!(state.recovery_probes_remaining, 1);
    // 旧探测迟到失败不得清空新一轮的探测预算。
    state.record_failure(1, probe_at + Duration::from_secs(1), old_probe);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 1);
    assert!(state
        .try_begin_attempt_at(probe_at + AUTO_COMPACT_RECOVERY_COOLDOWN + Duration::from_secs(1))
        .is_some());
}

#[test]
fn late_half_open_probe_neutral_abort_does_not_return_new_cycle_budget() {
    let now = Instant::now();
    let mut state = AutoCompactState::default();
    let first = state
        .try_begin_attempt_at(now)
        .expect("plain attempt admitted");
    state.record_failure(1, now, first);
    let probe_at = now + AUTO_COMPACT_RECOVERY_COOLDOWN;
    let old_probe = state
        .try_begin_attempt_at(probe_at)
        .expect("old half-open probe admitted");
    state.record_success();
    let second = state
        .try_begin_attempt_at(now)
        .expect("plain attempt admitted before new trip");
    state.record_failure(1, now, second);
    // 新周期已经消费了唯一的探测预算。
    assert!(state.try_begin_attempt_at(probe_at).is_some());
    assert_eq!(state.recovery_probes_remaining, 0);
    // 旧探测迟到中性取消不得归还新周期已消费的预算。
    state.release_recovery_probe(old_probe);
    assert_eq!(state.recovery_probes_remaining, 0);
    assert!(state.try_begin_attempt_at(probe_at).is_none());
}

#[test]
fn late_half_open_probe_success_does_not_reset_the_new_breaker() {
    let now = Instant::now();
    let mut state = AutoCompactState::default();
    let first = state
        .try_begin_attempt_at(now)
        .expect("plain attempt admitted");
    state.record_failure(1, now, first);
    let probe_at = now + AUTO_COMPACT_RECOVERY_COOLDOWN;
    let old_probe = state
        .try_begin_attempt_at(probe_at)
        .expect("old half-open probe admitted");
    state.record_success();
    let second = state
        .try_begin_attempt_at(now)
        .expect("plain attempt admitted before new trip");
    state.record_failure(1, now, second);
    // 旧探测迟到成功不得复位新一轮熔断。
    state.record_success_for(old_probe);
    assert!(state.circuit_broken);
    assert_eq!(state.recovery_probes_remaining, 1);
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
