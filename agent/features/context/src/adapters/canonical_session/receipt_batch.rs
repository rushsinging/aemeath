//! 同一步并发到达的独立工具共享一次提交。每次调用先获得会话共享许可，
//! 先得到提交锁的调用代同批提交。批次在同一生命周期阶段内完成持久化与结果发布。

use super::{
    CanonicalSessionRepository, ToolReceiptMutationData, ToolReceiptMutationError,
    ToolReceiptMutationReceiptData,
};
use std::sync::{Arc, Mutex, OnceLock, Weak};

type ReceiptResult = Result<ToolReceiptMutationReceiptData, ToolReceiptMutationError>;

struct Request {
    mutation: ToolReceiptMutationData,
    result: OnceLock<ReceiptResult>,
}

#[derive(Default)]
pub(super) struct ReceiptBatch {
    // 等待者被取消时不保留其请求。真正提交时才把仍在等待的请求升级为强引用。
    waiting: Mutex<Vec<Weak<Request>>>,
}

impl ReceiptBatch {
    fn register(&self, mutation: ToolReceiptMutationData) -> Arc<Request> {
        let request = Arc::new(Request {
            mutation,
            result: OnceLock::new(),
        });
        let mut waiting = self.waiting.lock().unwrap_or_else(|err| err.into_inner());
        waiting.retain(|entry| entry.strong_count() > 0);
        waiting.push(Arc::downgrade(&request));
        request
    }

    fn collect(&self, first: &Arc<Request>) -> Vec<Arc<Request>> {
        let mut batch = vec![Arc::clone(first)];
        let identity = &first.mutation.identity;
        if identity.agent {
            return batch;
        }
        let waiting = self.waiting.lock().unwrap_or_else(|err| err.into_inner());
        let peers = waiting
            .iter()
            .filter_map(Weak::upgrade)
            .skip_while(|entry| !Arc::ptr_eq(entry, first))
            .skip(1);
        for peer in peers {
            if peer.result.get().is_some() {
                continue;
            }
            let other = &peer.mutation.identity;
            if other.agent
                || identity.session_id != other.session_id
                || identity.run_id != other.run_id
                || identity.step_id != other.step_id
                || std::mem::discriminant(&first.mutation.next)
                    != std::mem::discriminant(&peer.mutation.next)
                || batch
                    .iter()
                    .any(|entry| entry.mutation.identity.runtime_call_id == other.runtime_call_id)
            {
                break;
            }
            batch.push(peer);
        }
        batch
    }
}

impl CanonicalSessionRepository {
    pub(super) async fn advance_receipts(
        &self,
        mutation: ToolReceiptMutationData,
    ) -> ReceiptResult {
        // Tokio 的 FIFO 读写锁让已排队的 clear / 切换 / 其它写者隔开两批回执。
        // 共享许可只允许并发登记，真正读改写会话仍由 commit 锁串行化。
        let admission = Arc::clone(&self.mutation_gate.admission).read_owned().await;
        let request = self.receipt_batch.register(mutation);
        let guard = Arc::clone(&self.mutation_gate.receipt_commit)
            .lock_owned()
            .await;
        if let Some(result) = request.result.get() {
            return result.clone();
        }
        // 同一轮 join_all 中的其余调用有机会登记，不设置定时等待窗口。
        tokio::task::yield_now().await;
        let current = self
            .session
            .read()
            .map_err(|error| ToolReceiptMutationError::Storage(error.to_string()))?
            .clone();
        let identity = &request.mutation.identity;
        if current.id != identity.session_id.as_str() {
            return Err(ToolReceiptMutationError::SessionNotFound(
                identity.session_id.clone(),
            ));
        }
        let mut advance = self
            .prepare_step_advance(
                &current,
                identity.run_id.as_ref(),
                identity.step_id.as_str(),
            )
            .await
            .map_err(ToolReceiptMutationError::Storage)?;
        // 读盘期间仍允许等待者撤回。到这里才接纳仍在等待的请求。
        let batch = self.receipt_batch.collect(&request);
        let candidate = &mut advance.candidate;
        let mut results = batch
            .iter()
            .map(|entry| {
                let mutation = &entry.mutation;
                let changed =
                    candidate.advance_loaded_receipt(mutation.clone(), advance.disk_only)?;
                let receipt = candidate
                    .tool_receipt(mutation)
                    .expect("advanced receipt must exist")
                    .clone();
                Ok(ToolReceiptMutationReceiptData { receipt, changed })
            })
            .collect::<Vec<ReceiptResult>>();
        let repo = self.clone();
        super::finish_commit((admission, guard), async move {
            if results
                .iter()
                .any(|result| result.as_ref().is_ok_and(|receipt| receipt.changed))
            {
                if let Err(error) = repo.commit_step_advance(&current, advance).await {
                    for result in &mut results {
                        // 幂等回放和非法迁移只依赖已提交状态，保留它们各自的结果。
                        if result.as_ref().is_ok_and(|receipt| receipt.changed) {
                            *result = Err(ToolReceiptMutationError::Storage(error.clone()));
                        }
                    }
                }
            }
            // 先发布同批结果再释放锁，提交者退出不会让等待者重复提交。
            for (entry, result) in batch.iter().zip(results) {
                entry.result.set(result).expect("receipt resolved twice");
            }
            request
                .result
                .get()
                .expect("request belongs to its batch")
                .clone()
        })
        .await
        .map_err(ToolReceiptMutationError::Storage)?
    }
}
