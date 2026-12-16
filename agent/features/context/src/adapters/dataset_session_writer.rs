use std::str::FromStr;
use std::sync::Arc;

use storage::{
    AtomicDatasetPort, DatasetChangeSetData, DatasetKeyData, DatasetMemberChangeData,
    DatasetMemberData, DatasetMemberReferenceData, DurabilityData, SafePathSegmentData,
    StorageNamespaceData, WriteOptionsData,
};

use crate::domain::session::{
    session_project_dir, CanonicalSession, SessionCommitPlan, SessionGenerationCodec,
    SessionGenerationManifest, SessionHistory,
};

pub struct DatasetCanonicalSessionWriter {
    dataset: Arc<dyn AtomicDatasetPort>,
}

#[async_trait::async_trait]
impl crate::adapters::CanonicalSessionWriter for DatasetCanonicalSessionWriter {
    async fn commit(
        &self,
        session_id: &str,
        expected_revision: u64,
        plan: SessionCommitPlan,
    ) -> Result<(), String> {
        self.commit_plan(session_id, expected_revision, plan).await
    }

    /// `/clear` 逻辑断点提交：以磁盘 persisted manifest 的最后一个 step
    /// 作为 clear 边界写入 state，走 preserving 增量路径——磁盘全部
    /// step 成员 reused 保留、零删除，供后期排查。
    async fn commit_clearing_history(
        &self,
        before: &CanonicalSession,
        mut after: CanonicalSession,
    ) -> Result<CanonicalSession, String> {
        let preferred_key = dataset_key_for_session(&after).map_err(|error| error.to_string())?;
        let project_dir = session_project_dir(&after);
        let (dataset_key, manifest) = self
            .resolve_write_target(
                &after.id,
                project_dir.as_ref(),
                after.metadata.origin,
                preferred_key,
            )
            .await?;
        if !manifest.members().is_empty() {
            let persisted_manifest = self
                .read_persisted_generation_manifest(&dataset_key)
                .await?;
            after.cleared_after = persisted_manifest
                .steps()
                .last()
                .map(|reference| reference.cursor().clone());
        }
        self.save_incremental(before, &after).await?;
        Ok(after)
    }

    /// 数据集为空集时以内存全量快照重建：磁盘是空集、内存是唯一真相源，
    /// 全量重建不丢任何数据。数据集非空时 fail-closed（防覆盖并发写者）。
    ///
    /// 重建后磁盘 manifest 修订号 = session.revision，后续增量提交自然对齐。
    async fn rebuild_empty_dataset(
        &self,
        session_id: &str,
        session: &CanonicalSession,
    ) -> Result<(), String> {
        let preferred_key = dataset_key_for_session(session).map_err(|error| error.to_string())?;
        let project_dir = session_project_dir(session);
        let (_, manifest) = self
            .resolve_write_target(
                &session.id,
                project_dir.as_ref(),
                session.metadata.origin,
                preferred_key,
            )
            .await?;
        if !manifest.members().is_empty() {
            return Err("Session 数据集非空，拒绝全量重建".to_string());
        }
        if session.revision == 0 {
            return Err("Session 修订号为 0，无需全量重建".to_string());
        }
        let plan =
            SessionCommitPlan::complete_snapshot(session).map_err(|error| error.to_string())?;
        plan.validate_rebuild_boundary(session_id, session.revision - 1)
            .map_err(|error| error.to_string())?;
        self.commit(session_id, plan).await
    }
}

impl DatasetCanonicalSessionWriter {
    pub fn new(dataset: Arc<dyn AtomicDatasetPort>) -> Self {
        Self { dataset }
    }

    /// 读取磁盘 primary generation 的 manifest member（解码后的持久化
    /// steps 索引），供增量与 clear 断点提交对齐磁盘真相。
    async fn read_persisted_generation_manifest(
        &self,
        dataset_key: &DatasetKeyData,
    ) -> Result<SessionGenerationManifest, String> {
        let manifest_member_name =
            SafePathSegmentData::from_str(SessionGenerationManifest::manifest_member_name())
                .map_err(|error| error.to_string())?;
        let persisted_manifest = self
            .dataset
            .read_consistent(dataset_key, std::slice::from_ref(&manifest_member_name))
            .await
            .map_err(|error| error.to_string())?;
        let storage::DatasetReadOutcomeData::Found(persisted_manifest) = persisted_manifest else {
            return Err("Session generation manifest 不存在".to_string());
        };
        SessionGenerationCodec::decode_manifest(
            persisted_manifest
                .members()
                .first()
                .ok_or_else(|| "Session generation manifest 不存在".to_string())?
                .bytes(),
        )
        .map_err(|error| error.to_string())
    }

    pub async fn save_initial(&self, session: &CanonicalSession) -> Result<(), String> {
        let changes = SessionCommitPlan::initial(session).map_err(|error| error.to_string())?;
        self.commit(session.id.as_str(), changes).await
    }

    /// 解析真实写入位置：首选 project 分目录 key 为空时，若旧平铺 key 已
    /// 归属同一 project 的现存数据集，则沿用平铺 key，避免按新 key 写入
    /// 仅含活动快照的 dataset 遮蔽旧档中未装载的历史成员。
    async fn resolve_write_target(
        &self,
        session_id: &str,
        project_dir: Option<&SafePathSegmentData>,
        origin: Option<crate::domain::session::SessionOrigin>,
        preferred_key: DatasetKeyData,
    ) -> Result<(DatasetKeyData, storage::DatasetManifestData), String> {
        let preferred_manifest = self
            .dataset
            .read_manifest(&preferred_key)
            .await
            .map_err(|error| error.to_string())?;
        if !preferred_manifest.members().is_empty()
            || project_dir.is_none()
            || origin == Some(crate::domain::session::SessionOrigin::SubRun)
        {
            return Ok((preferred_key, preferred_manifest));
        }
        let flat_key = session_dataset_key(session_id).map_err(|error| error.to_string())?;
        let flat_manifest = self
            .dataset
            .read_manifest(&flat_key)
            .await
            .map_err(|error| error.to_string())?;
        if flat_manifest.members().is_empty() {
            return Ok((preferred_key, preferred_manifest));
        }
        let owner = self.flat_dataset_project_dir(&flat_key, session_id).await?;
        if owner.as_ref() == project_dir {
            return Ok((flat_key, flat_manifest));
        }
        Ok((preferred_key, preferred_manifest))
    }

    /// 旧平铺 dataset 的历史归属 project 目录段；归属或内容无法确认时
    /// fail-closed，绝不跨项目复用或覆盖平铺档案。
    async fn flat_dataset_project_dir(
        &self,
        flat_key: &DatasetKeyData,
        session_id: &str,
    ) -> Result<Option<SafePathSegmentData>, String> {
        let manifest = self.read_persisted_generation_manifest(flat_key).await?;
        if manifest.session_id() != session_id {
            return Ok(None);
        }
        dataset_project_dir(
            &self.dataset,
            flat_key,
            session_id,
            manifest.state_member_name(),
            manifest.metadata_member_name(),
        )
        .await
    }

    pub async fn save_incremental(
        &self,
        before: &CanonicalSession,
        after: &CanonicalSession,
    ) -> Result<(), String> {
        let preferred_key = dataset_key_for_session(after).map_err(|error| error.to_string())?;
        let project_dir = session_project_dir(after);
        let (dataset_key, manifest) = self
            .resolve_write_target(
                &after.id,
                project_dir.as_ref(),
                after.metadata.origin,
                preferred_key,
            )
            .await?;
        if manifest.members().is_empty() {
            return self.save_initial(after).await;
        }
        let persisted_manifest = self
            .read_persisted_generation_manifest(&dataset_key)
            .await?;
        let mut changes = SessionCommitPlan::between_preserving_unloaded_steps(
            before,
            after,
            &persisted_manifest,
        )
        .map_err(|error| error.to_string())?;
        changes
            .validate_commit_boundary(after.id.as_str(), before.revision, &persisted_manifest)
            .map_err(|error| error.to_string())?;
        promote_missing_reuse_evidence(&manifest, &mut changes)?;
        self.commit_with_manifest(after.id.as_str(), &dataset_key, &manifest, changes)
            .await
    }

    pub async fn commit_plan(
        &self,
        session_id: &str,
        expected_revision: u64,
        mut plan: SessionCommitPlan,
    ) -> Result<(), String> {
        let preferred_key = dataset_key_for_plan(
            session_id,
            plan.project_dir(),
            plan.origin(),
            plan.subrun_parent_session_id(),
        )
        .map_err(|error| error.to_string())?;
        let project_dir = plan.project_dir().cloned();
        let origin = plan.origin();
        let (dataset_key, manifest) = self
            .resolve_write_target(session_id, project_dir.as_ref(), origin, preferred_key)
            .await?;
        if manifest.members().is_empty() {
            plan.validate_initial_commit_boundary(session_id, expected_revision)
                .map_err(|error| error.to_string())?;
            promote_missing_reuse_evidence(&manifest, &mut plan)?;
            return self
                .commit_with_manifest(session_id, &dataset_key, &manifest, plan)
                .await;
        }
        let persisted_manifest = self
            .read_persisted_generation_manifest(&dataset_key)
            .await?;
        let persisted_revision = persisted_manifest.revision();
        if persisted_revision != expected_revision {
            return Err(format!(
                "Session 数据集修订号已变更: expected={expected_revision}, actual={persisted_revision}"
            ));
        }
        plan.validate_commit_boundary(session_id, expected_revision, &persisted_manifest)
            .map_err(|error| error.to_string())?;
        plan.reconcile_persisted_steps(&persisted_manifest)
            .map_err(|error| error.to_string())?;
        promote_missing_reuse_evidence(&manifest, &mut plan)?;
        self.commit_with_manifest(session_id, &dataset_key, &manifest, plan)
            .await
    }

    async fn commit(&self, session_id: &str, changes: SessionCommitPlan) -> Result<(), String> {
        let preferred_key = dataset_key_for_plan(
            session_id,
            changes.project_dir(),
            changes.origin(),
            changes.subrun_parent_session_id(),
        )
        .map_err(|error| error.to_string())?;
        let project_dir = changes.project_dir().cloned();
        let origin = changes.origin();
        let (dataset_key, manifest) = self
            .resolve_write_target(session_id, project_dir.as_ref(), origin, preferred_key)
            .await?;
        self.commit_with_manifest(session_id, &dataset_key, &manifest, changes)
            .await
    }

    async fn commit_with_manifest(
        &self,
        session_id: &str,
        dataset_key: &DatasetKeyData,
        manifest: &storage::DatasetManifestData,
        mut changes: SessionCommitPlan,
    ) -> Result<(), String> {
        if changes
            .reconcile_cleared_after_with_manifest()
            .map_err(|error| error.to_string())?
        {
            log::warn!(
                target: crate::LOG_TARGET,
                "session_commit_clear_boundary_trimmed session_id={session_id}"
            );
        }
        let dataset_changes =
            map_session_changes(manifest, changes).map_err(|error| error.to_string())?;
        self.dataset
            .commit_incremental(
                dataset_key,
                &dataset_changes,
                WriteOptionsData::new(DurabilityData::ProcessCrashSafe),
            )
            .await
            .map_err(|error| error.to_string())?;
        Ok(())
    }
}

/// 读取 dataset 当前 state/metadata 推导其 project 归属目录段。
/// state/metadata 缺失、损坏或 identity 不一致时 fail-closed。
pub(super) async fn dataset_project_dir(
    dataset: &Arc<dyn AtomicDatasetPort>,
    dataset_key: &DatasetKeyData,
    session_id: &str,
    state_member_name: &str,
    metadata_member_name: &str,
) -> Result<Option<SafePathSegmentData>, String> {
    let state_name =
        SafePathSegmentData::from_str(state_member_name).map_err(|error| error.to_string())?;
    let metadata_name =
        SafePathSegmentData::from_str(metadata_member_name).map_err(|error| error.to_string())?;
    let outcome = dataset
        .read_consistent(dataset_key, &[state_name, metadata_name])
        .await
        .map_err(|error| error.to_string())?;
    let storage::DatasetReadOutcomeData::Found(read) = outcome else {
        return Err("Session 数据集 state 或 metadata member 缺失".to_string());
    };
    let by_name = read
        .members()
        .iter()
        .map(|member| (member.name().as_str(), member.bytes()))
        .collect::<std::collections::HashMap<_, _>>();
    let state_bytes = by_name
        .get(state_member_name)
        .ok_or_else(|| "Session 数据集 state member 缺失".to_string())?;
    let metadata_bytes = by_name
        .get(metadata_member_name)
        .ok_or_else(|| "Session 数据集 metadata member 缺失".to_string())?;
    let state =
        SessionGenerationCodec::decode_state(state_bytes).map_err(|error| error.to_string())?;
    let metadata = SessionGenerationCodec::decode_metadata(metadata_bytes)
        .map_err(|error| error.to_string())?;
    if state.session_id() != session_id || metadata.session_id() != session_id {
        return Ok(None);
    }
    let session = state.into_session(metadata, SessionHistory::from_slices(Vec::new()));
    Ok(session_project_dir(&session))
}

pub(super) fn session_dataset_key(
    session_id: &str,
) -> Result<DatasetKeyData, share::error::DomainError> {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![SafePathSegmentData::from_str(&format!(
            "{session_id}.dataset"
        ))?],
    )
}

/// 按 project 分目录的 dataset key：`<project-dir>/<session-id>.dataset`。
pub(super) fn session_dataset_key_scoped(
    project_dir: &SafePathSegmentData,
    session_id: &str,
) -> Result<DatasetKeyData, share::error::DomainError> {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![
            project_dir.clone(),
            SafePathSegmentData::from_str(&format!("{session_id}.dataset"))?,
        ],
    )
}

/// sub run 存档的 key（#2160 P2）：`<project-dir>/subruns/<sub-id>.dataset`。
///
/// 独立 dataset 保证 manifest 与父 session 解耦、可单独清理；`subruns` 段使
/// `list_for_project` 的「按 project/session 两段解析」天然跳过它。
pub(super) fn subrun_dataset_key_scoped(
    project_dir: &SafePathSegmentData,
    parent_session_id: &str,
    sub_run_id: &str,
) -> Result<DatasetKeyData, share::error::DomainError> {
    DatasetKeyData::new(
        StorageNamespaceData::Session,
        vec![
            project_dir.clone(),
            SafePathSegmentData::from_str("subruns")?,
            SafePathSegmentData::from_str(parent_session_id)?,
            SafePathSegmentData::from_str(&format!("{sub_run_id}.dataset"))?,
        ],
    )
}

/// session 写入位置的 key：workspace 捕获了 project identity 时落到
/// project 目录段下，否则退回平铺（无归属信息的 session 维持旧布局）。
///
/// `origin = SubRun` 的存档改落 `subruns/` 子空间（#2160 P2）。
fn dataset_key_for_session(
    session: &CanonicalSession,
) -> Result<DatasetKeyData, share::error::DomainError> {
    if session.metadata.origin == Some(crate::domain::session::SessionOrigin::SubRun) {
        let parent = session
            .metadata
            .parent_session_id
            .as_deref()
            .unwrap_or("unknown-parent");
        return match session_project_dir(session) {
            Some(project_dir) => subrun_dataset_key_scoped(&project_dir, parent, &session.id),
            None => DatasetKeyData::new(
                StorageNamespaceData::Session,
                vec![
                    SafePathSegmentData::from_str("subruns")?,
                    SafePathSegmentData::from_str(parent)?,
                    SafePathSegmentData::from_str(&format!("{}.dataset", session.id))?,
                ],
            ),
        };
    }
    match session_project_dir(session) {
        Some(project_dir) => session_dataset_key_scoped(&project_dir, &session.id),
        None => session_dataset_key(&session.id),
    }
}

/// 提交计划写入位置的 key：plan 构建时携带的 project 目录段决定布局。
fn dataset_key_for_plan(
    session_id: &str,
    project_dir: Option<&SafePathSegmentData>,
    origin: Option<crate::domain::session::SessionOrigin>,
    parent_session_id: Option<&str>,
) -> Result<DatasetKeyData, share::error::DomainError> {
    if origin == Some(crate::domain::session::SessionOrigin::SubRun) {
        let _ = session_id;
        return match project_dir {
            Some(project_dir) => subrun_dataset_key_scoped(
                project_dir,
                parent_session_id.unwrap_or("unknown-parent"),
                session_id,
            ),
            None => DatasetKeyData::new(
                StorageNamespaceData::Session,
                vec![
                    SafePathSegmentData::from_str("subruns")?,
                    SafePathSegmentData::from_str(parent_session_id.unwrap_or("unknown-parent"))?,
                    SafePathSegmentData::from_str(&format!("{session_id}.dataset"))?,
                ],
            ),
        };
    }
    match project_dir {
        Some(project_dir) => session_dataset_key_scoped(project_dir, session_id),
        None => session_dataset_key(session_id),
    }
}

fn promote_missing_reuse_evidence(
    manifest: &storage::DatasetManifestData,
    plan: &mut SessionCommitPlan,
) -> Result<(), String> {
    plan.promote_reuse_fallbacks(|name| {
        SafePathSegmentData::from_str(name)
            .ok()
            .is_some_and(|safe_name| manifest.member_evidence(&safe_name).is_some())
    });
    let missing_name = plan.reused_members().iter().find(|name| {
        SafePathSegmentData::from_str(name)
            .ok()
            .is_none_or(|safe_name| manifest.member_evidence(&safe_name).is_none())
    });
    if let Some(name) = missing_name {
        return Err(missing_reuse_evidence(name).to_string());
    }
    Ok(())
}

fn map_session_changes(
    manifest: &storage::DatasetManifestData,
    changes: SessionCommitPlan,
) -> Result<DatasetChangeSetData, share::error::DomainError> {
    let changed_members = changes
        .changed_members()
        .iter()
        .map(|member| {
            Ok(DatasetMemberChangeData::Replace(DatasetMemberData::new(
                SafePathSegmentData::from_str(member.name())?,
                member.bytes().to_vec(),
            )))
        })
        .collect::<Result<Vec<_>, share::error::DomainError>>()?;
    let reused_members = changes
        .reused_members()
        .iter()
        .map(|name| {
            let safe_name = SafePathSegmentData::from_str(name)?;
            manifest
                .member_evidence(&safe_name)
                .cloned()
                .ok_or_else(|| missing_reuse_evidence(name))
        })
        .collect::<Result<Vec<DatasetMemberReferenceData>, share::error::DomainError>>()?;
    let removed_members = changes
        .removed_members()
        .iter()
        .map(|name| SafePathSegmentData::from_str(name))
        .collect::<Result<Vec<_>, share::error::DomainError>>()?;

    DatasetChangeSetData::new(manifest.revision().clone(), changed_members, reused_members)?
        .with_removed_members(removed_members)
}

fn missing_reuse_evidence(name: &str) -> share::error::DomainError {
    share::error::DomainError::invalid(
        "context",
        format!("Session 待复用成员不属于当前数据集修订号：{name}"),
    )
}
