//! 自动压缩断路器
//!
//! 跟踪连续压缩失败次数，超过阈值后跳闸；冷却后只允许有界半开探测，
//! 由一次真实成功复位。中性跳过（取消、结构冲突等）不计入失败。

use super::constants::{AUTO_COMPACT_RECOVERY_COOLDOWN, AUTO_COMPACT_RECOVERY_PROBES};
use std::time::Instant;

/// 断路器运行态的结构化快照，供诊断与测试消费。
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoCompactStateSnapshot {
    pub compaction_count: u32,
    pub consecutive_failures: u8,
    pub circuit_broken: bool,
    pub recovery_probes_remaining: u8,
}

/// 一次自动压缩尝试的准入身份：把结果绑定到准入时的熔断周期与探测角色，
/// 防止旧周期尝试迟到失败、取消或成功污染新一轮熔断状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoCompactAttemptIdentity {
    cycle: u64,
    half_open_probe: bool,
}

impl AutoCompactAttemptIdentity {
    /// 本次尝试是否消费了熔断后的有界半开探测预算。
    pub fn is_half_open_probe(self) -> bool {
        self.half_open_probe
    }
}

/// 跟踪会话内跨轮次的自动压缩状态。
#[derive(Debug, Clone, Default)]
pub struct AutoCompactState {
    /// 本次会话中已执行的压缩次数。
    pub compaction_count: u32,
    /// 连续失败次数。成功后重置。
    pub consecutive_failures: u8,
    /// 断路器是否已跳闸。
    pub circuit_broken: bool,
    /// 冷却结束时间；`None` 表示未跳闸。
    cooldown_until: Option<Instant>,
    /// 本次跳闸后仍允许的半开探测次数。
    recovery_probes_remaining: u8,
    /// 熔断周期编号；每次跳闸（含半开失败重开）与成功复位都会推进。
    cycle: u64,
}

impl AutoCompactState {
    /// 手动提交成功：无条件复位失败计数器与半开探测预算，并开启新周期。
    pub fn record_success(&mut self) {
        self.compaction_count += 1;
        self.consecutive_failures = 0;
        self.circuit_broken = false;
        self.cooldown_until = None;
        self.recovery_probes_remaining = 0;
        self.cycle = self.cycle.wrapping_add(1);
    }

    /// 以尝试身份记录成功：旧周期的迟到成功不得复位当前熔断。
    pub fn record_success_for(&mut self, attempt: AutoCompactAttemptIdentity) {
        if !self.is_current_attempt(attempt) {
            log::debug!(
                target: crate::LOG_TARGET,
                "[autocompact] ignoring stale success from previous breaker cycle"
            );
            return;
        }
        self.record_success();
    }

    /// 记录一次真实失败 — 递增失败计数器，达到配置上限后跳闸并进入冷却。
    ///
    /// 半开探测期间的失败会重新打开断路器且不再补充探测预算，保证重试有界。
    /// 旧周期尝试的迟到失败会被忽略，不得清空新一轮探测预算。
    pub fn record_failure(
        &mut self,
        failure_limit: u8,
        now: Instant,
        attempt: AutoCompactAttemptIdentity,
    ) {
        if !self.is_current_attempt(attempt) {
            log::debug!(
                target: crate::LOG_TARGET,
                "[autocompact] ignoring stale failure from previous breaker cycle"
            );
            return;
        }
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.circuit_broken {
            // 使用准入时的身份。普通尝试可在其他请求触发熔断之后才返回。
            if !attempt.half_open_probe {
                return;
            }
            self.recovery_probes_remaining = 0;
            self.cooldown_until = Some(now + AUTO_COMPACT_RECOVERY_COOLDOWN);
            self.cycle = self.cycle.wrapping_add(1);
            log::warn!(
                target: crate::LOG_TARGET,
                "[autocompact] half-open probe failed after {} consecutive failures — breaker re-opened for {:?}",
                self.consecutive_failures,
                AUTO_COMPACT_RECOVERY_COOLDOWN
            );
            return;
        }
        if self.consecutive_failures >= failure_limit.max(1) {
            self.circuit_broken = true;
            self.recovery_probes_remaining = AUTO_COMPACT_RECOVERY_PROBES;
            self.cooldown_until = Some(now + AUTO_COMPACT_RECOVERY_COOLDOWN);
            self.cycle = self.cycle.wrapping_add(1);
            log::warn!(
                target: crate::LOG_TARGET,
                "[autocompact] circuit breaker tripped after {} consecutive failures — cooling down for {:?}, recovery_probes={}",
                self.consecutive_failures,
                AUTO_COMPACT_RECOVERY_COOLDOWN,
                self.recovery_probes_remaining
            );
        }
    }

    /// 申请一次自动压缩尝试：正常状态直接准入；熔断状态下消费一次有界半开探测，
    /// 返回绑定当前周期的尝试身份。
    pub fn try_begin_attempt(&mut self) -> Option<AutoCompactAttemptIdentity> {
        self.try_begin_attempt_at(Instant::now())
    }

    /// 在指定时刻申请尝试（测试注入时钟）。
    pub fn try_begin_attempt_at(&mut self, now: Instant) -> Option<AutoCompactAttemptIdentity> {
        if !self.circuit_broken {
            return Some(AutoCompactAttemptIdentity {
                cycle: self.cycle,
                half_open_probe: false,
            });
        }
        if !self.half_open_probe_ready_at(now) {
            return None;
        }
        self.recovery_probes_remaining = self.recovery_probes_remaining.saturating_sub(1);
        log::info!(
            target: crate::LOG_TARGET,
            "[autocompact] circuit breaker half-open — allowing one bounded recovery probe (remaining={})",
            self.recovery_probes_remaining
        );
        Some(AutoCompactAttemptIdentity {
            cycle: self.cycle,
            half_open_probe: true,
        })
    }

    /// 归还未消费的半开探测预算：中性中止（取消、结构冲突）不是探测失败。
    /// 仅当尝试属于当前熔断周期且确实是半开探测时才归还，避免旧探测污染新一轮预算。
    pub fn release_recovery_probe(&mut self, attempt: AutoCompactAttemptIdentity) {
        if !attempt.half_open_probe || !self.is_current_attempt(attempt) || !self.circuit_broken {
            return;
        }
        self.recovery_probes_remaining = self
            .recovery_probes_remaining
            .saturating_add(1)
            .min(AUTO_COMPACT_RECOVERY_PROBES);
    }

    /// 结构化快照，供诊断与测试消费。
    #[cfg(test)]
    pub fn snapshot(&self) -> AutoCompactStateSnapshot {
        AutoCompactStateSnapshot {
            compaction_count: self.compaction_count,
            consecutive_failures: self.consecutive_failures,
            circuit_broken: self.circuit_broken,
            recovery_probes_remaining: self.recovery_probes_remaining,
        }
    }

    fn is_current_attempt(&self, attempt: AutoCompactAttemptIdentity) -> bool {
        attempt.cycle == self.cycle
    }

    fn half_open_probe_ready_at(&self, now: Instant) -> bool {
        self.recovery_probes_remaining > 0
            && self
                .cooldown_until
                .is_some_and(|cooldown_until| now >= cooldown_until)
    }
}

#[cfg(test)]
#[path = "autocompact_tests.rs"]
mod autocompact_tests;
