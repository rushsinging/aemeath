use async_trait::async_trait;
use hook::{HookCancellationSignal, HookDispatcher, HookInvocationData, HookOutcomeData};

/// 子运行复用工具编排接口，但不持有任何用户订阅或可转发的执行器。
pub(crate) struct DisabledHooks;

#[async_trait]
impl HookDispatcher for DisabledHooks {
    async fn dispatch(
        &self,
        _invocation: HookInvocationData,
        _cancellation: &dyn HookCancellationSignal,
    ) -> HookOutcomeData {
        HookOutcomeData::proceed()
    }
}

#[cfg(test)]
#[path = "empty_tests.rs"]
mod tests;
