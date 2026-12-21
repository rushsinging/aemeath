use super::*;

fn test_ctx() -> ToolExecutionContext {
    crate::domain::fakes::TestToolExecutionContextBuilder::new(std::path::PathBuf::from("."))
        .build()
}

fn task_spec(subject: &str) -> task::TaskCreateSpecData {
    task::TaskCreateSpecData::try_new(
        subject.into(),
        String::new(),
        None,
        task::TaskPriorityData::Normal,
    )
    .unwrap()
}

fn setup() -> (Arc<task::TaskStore>, Vec<task::TaskIdData>) {
    let store = Arc::new(task::TaskStore::new());
    store
        .create_batch(
            task::BatchCreateSpecData::try_new("batch".into()).unwrap(),
            1,
        )
        .unwrap();
    let ids = ["目标", "前置一", "前置二"]
        .into_iter()
        .enumerate()
        .map(|(index, subject)| {
            store
                .create_task(task_spec(subject), index as u64 + 2)
                .unwrap()
                .value
                .id()
        })
        .collect();
    (store, ids)
}

#[tokio::test]
async fn task_block_by_replaces_complete_dependency_list_and_clears_it() {
    let (store, ids) = setup();
    let access: Arc<dyn task::TaskAccess> = store.clone();
    let tool = TaskBlockByTool { access };

    let replaced = tool
        .call(
            serde_json::json!({"id": "1", "block_by_ids": ["2", "3"]}),
            &test_ctx(),
        )
        .await;
    assert!(!replaced.is_error, "{}", replaced.text);
    assert_eq!(store.get(ids[0]).unwrap().blocked_by(), &[ids[1], ids[2]]);
    assert_eq!(
        replaced.data.unwrap().blocked_by_ids,
        vec!["2".to_string(), "3".to_string()]
    );

    let cleared = tool
        .call(
            serde_json::json!({"id": "1", "block_by_ids": []}),
            &test_ctx(),
        )
        .await;
    assert!(!cleared.is_error, "{}", cleared.text);
    assert!(store.get(ids[0]).unwrap().blocked_by().is_empty());
}

#[tokio::test]
async fn task_block_by_rejects_duplicate_and_unknown_ids_without_mutation() {
    let (store, ids) = setup();
    let access: Arc<dyn task::TaskAccess> = store.clone();
    let tool = TaskBlockByTool { access };

    for input in [
        serde_json::json!({"id": "1", "block_by_ids": ["2", "2"]}),
        serde_json::json!({"id": "1", "block_by_ids": ["99"]}),
        serde_json::json!({"id": "1", "block_by_ids": ["1"]}),
    ] {
        let revision_before = store.revision();
        let result = tool.call(input, &test_ctx()).await;
        assert!(result.is_error);
        assert_eq!(store.revision(), revision_before);
        assert!(store.get(ids[0]).unwrap().blocked_by().is_empty());
    }
}

#[tokio::test]
async fn task_block_by_not_found_on_empty_current_list_gives_taskcreate_guidance() {
    // 复现 #1990：空当前列表下 TaskBlockBy 报错必须引导 TaskCreate，而非裸 not found。
    let store = Arc::new(task::TaskStore::new());
    store
        .create_batch(
            task::BatchCreateSpecData::try_new("batch".into()).unwrap(),
            1,
        )
        .unwrap();
    let tool = TaskBlockByTool {
        access: store.clone(),
    };

    let result = tool
        .call(
            serde_json::json!({"id": "1", "block_by_ids": ["2"]}),
            &test_ctx(),
        )
        .await;

    assert!(result.is_error);
    assert!(
        result.text.contains("Task not found in current task list"),
        "{}",
        result.text
    );
    assert!(result.text.contains("TaskCreate"), "{}", result.text);
}

#[tokio::test]
async fn task_block_by_cycle_error_uses_list_seq_across_batches() {
    let store = Arc::new(task::TaskStore::new());
    // 首列表占位一项：次列表内部任务 ID 为 2、3，而列表内 seq 仍为 1、2。
    store
        .create_batch(
            task::BatchCreateSpecData::try_new("first".into()).unwrap(),
            1,
        )
        .unwrap();
    store.create_task(task_spec("首列表任务"), 2).unwrap();
    store
        .create_batch(
            task::BatchCreateSpecData::try_new("second".into()).unwrap(),
            3,
        )
        .unwrap();
    let first = store.create_task(task_spec("任务一"), 4).unwrap().value;
    let second = store.create_task(task_spec("任务二"), 5).unwrap().value;
    assert_eq!(first.id().get(), 2);
    assert_eq!(second.id().get(), 3);
    let tool = TaskBlockByTool {
        access: store.clone(),
    };

    let linked = tool
        .call(
            serde_json::json!({"id": "1", "block_by_ids": ["2"]}),
            &test_ctx(),
        )
        .await;
    assert!(!linked.is_error, "{}", linked.text);

    let revision_before = store.revision();
    let cyclic = tool
        .call(
            serde_json::json!({"id": "2", "block_by_ids": ["1"]}),
            &test_ctx(),
        )
        .await;

    assert!(cyclic.is_error);
    assert!(
        cyclic.text.contains("依赖边会形成环：#2 -> #1"),
        "{}",
        cyclic.text
    );
    assert!(!cyclic.text.contains("3 -> 2"), "{}", cyclic.text);
    assert_eq!(store.revision(), revision_before);
    assert!(store.get(second.id()).unwrap().blocked_by().is_empty());
}
