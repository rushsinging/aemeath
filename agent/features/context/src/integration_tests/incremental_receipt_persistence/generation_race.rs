//! 用真实的 previous 提升模拟 A → B → A。会话修订号和成员名保持相同，
//! 读取索引时的数据集修订号不同，最终 CAS 单独无法识别这次交错。
use super::{identity, repository, session_with_steps, Fixture};
use crate::{
    DatasetCanonicalSessionWriter, SessionGenerationManifest, SessionRepository,
    ToolReceiptMutationData, ToolReceiptMutationError,
};
use share::error::DomainError;
use std::sync::Arc;
use storage::{
    AtomicDatasetPort, DatasetChangeSetData, DatasetCommitReceiptData, DatasetKeyData,
    DatasetManifestData, DatasetMemberData, DatasetReadOutcomeData, DatasetRevisionData,
    DeleteOptionsData, DeleteOutcomeData, GenerationData, QuarantineOutcomeData, QuarantineReason,
    SafePathSegmentData, StorageNamespaceData, TransactionScopeData, WriteOptionsData,
};

struct SwapDuringIndexRead(Arc<dyn AtomicDatasetPort>);

#[async_trait::async_trait]
impl AtomicDatasetPort for SwapDuringIndexRead {
    async fn read_manifest(
        &self,
        key: &DatasetKeyData,
    ) -> Result<DatasetManifestData, DomainError> {
        self.0.read_manifest(key).await
    }

    async fn read_consistent(
        &self,
        key: &DatasetKeyData,
        names: &[SafePathSegmentData],
    ) -> Result<DatasetReadOutcomeData, DomainError> {
        assert_eq!(names.len(), 1);
        assert_eq!(
            names[0].as_str(),
            SessionGenerationManifest::manifest_member_name()
        );
        let other = self.0.promote_previous(key).await?;
        let read = self.0.read_consistent(key, names).await?;
        let original = self.0.promote_previous(key).await?;
        assert_ne!(original.revision(), other.revision());
        Ok(read)
    }

    async fn commit_patch(
        &self,
        key: &DatasetKeyData,
        expected: &DatasetRevisionData,
        members: &[DatasetMemberData],
        options: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        self.0.commit_patch(key, expected, members, options).await
    }

    async fn list_datasets(
        &self,
        _: StorageNamespaceData,
    ) -> Result<Vec<DatasetKeyData>, DomainError> {
        unreachable!()
    }
    async fn delete_all_generations(
        &self,
        _: &DatasetKeyData,
        _: DeleteOptionsData,
    ) -> Result<DeleteOutcomeData, DomainError> {
        unreachable!()
    }
    async fn read_previous(
        &self,
        _: &DatasetKeyData,
        _: &[SafePathSegmentData],
    ) -> Result<DatasetReadOutcomeData, DomainError> {
        unreachable!()
    }
    async fn commit_atomic(
        &self,
        _: &DatasetKeyData,
        _: &DatasetRevisionData,
        _: &[DatasetMemberData],
        _: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        unreachable!()
    }
    async fn commit_incremental(
        &self,
        _: &DatasetKeyData,
        _: &DatasetChangeSetData,
        _: WriteOptionsData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        unreachable!()
    }
    async fn promote_previous(
        &self,
        _: &DatasetKeyData,
    ) -> Result<DatasetCommitReceiptData, DomainError> {
        unreachable!()
    }
    async fn quarantine(
        &self,
        _: &DatasetKeyData,
        _: GenerationData,
        _: TransactionScopeData,
        _: QuarantineReason,
    ) -> Result<QuarantineOutcomeData, DomainError> {
        unreachable!()
    }
}

#[tokio::test]
async fn receipt_rejects_index_from_intervening_generation_even_when_cas_matches_again() {
    let mut other = session_with_steps(2);
    other.run_slices = other
        .run_slices
        .iter()
        .rev()
        .map(|slice| slice.as_ref().clone())
        .collect();
    let fixture = Fixture::new(&other).await;
    let session = session_with_steps(2);
    fixture.writer.save_initial(&session).await.unwrap();
    let original = fixture.dataset.read_manifest(&fixture.key).await.unwrap();
    let writer = Arc::new(DatasetCanonicalSessionWriter::new(Arc::new(
        SwapDuringIndexRead(fixture.dataset.clone()),
    )));
    let (repo, holder) = repository(writer, session);
    let before = holder.read().unwrap().clone();
    let result = repo
        .advance_tool_receipt(ToolReceiptMutationData::running(identity(0)))
        .await;
    assert!(
        matches!(result, Err(ToolReceiptMutationError::Storage(ref message)) if message.contains("读取会话索引期间数据集已变化")),
        "{result:?}"
    );
    assert!(Arc::ptr_eq(&before, &holder.read().unwrap()));
    let persisted = fixture.dataset.read_manifest(&fixture.key).await.unwrap();
    assert_eq!(persisted.revision(), original.revision());
    fixture
        .assert_manifest(1, &[super::cursor(0), super::cursor(1)])
        .await;
}
