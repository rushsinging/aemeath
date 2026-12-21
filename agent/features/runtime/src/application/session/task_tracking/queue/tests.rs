use std::io;

use task::tracking::{GoalId, Source, SourceKind};
use task::{TaskIdData, TaskRevisionData};

use super::super::{Entry, Fact};
use super::constants::{MAX_IDENTIFIER_BYTES, MAX_SUMMARY_BYTES, MEMORY_ENTRY_LIMIT};
use super::Queue;

fn fact(kind: SourceKind, summary: &str) -> Fact {
    Fact {
        source: Source {
            event: format!("event-{summary}"),
            kind,
            summary: summary.to_owned(),
        },
        run: "run-1".to_owned(),
        execution: Some("exec-1".to_owned()),
        urgent: false,
    }
}

fn entry(seq: u64, summary: &str) -> Entry {
    Entry {
        seq,
        fact: fact(SourceKind::UserRequest, summary),
    }
}

fn unsupported_entry(seq: u64) -> Entry {
    Entry {
        seq,
        fact: fact(
            SourceKind::Verified {
                goal: GoalId(1),
                task: TaskIdData::new(1),
                requirement: TaskRevisionData::new(1),
                criteria: vec!["criterion".to_owned()],
            },
            "unsupported",
        ),
    }
}

fn seqs(entries: &[Entry]) -> Vec<u64> {
    entries.iter().map(|entry| entry.seq).collect()
}

#[test]
fn spills_beyond_memory_limit_and_preserves_order() {
    let total = MEMORY_ENTRY_LIMIT + 6;
    let mut queue = Queue::default();
    for seq in 0..total as u64 {
        queue.push(entry(seq, &format!("summary-{seq}"))).unwrap();
    }
    assert_eq!(queue.len(), total);

    let first = queue.prefix(5).unwrap();
    assert_eq!(seqs(&first), vec![0, 1, 2, 3, 4]);
    let repeated = queue.prefix(5).unwrap();
    assert_eq!(seqs(&repeated), vec![0, 1, 2, 3, 4]);

    queue.consume(2);
    assert_eq!(queue.len(), total - 2);
    let next = queue.prefix(3).unwrap();
    assert_eq!(seqs(&next), vec![2, 3, 4]);
    assert_eq!(next[0].fact.source.summary, "summary-2");
    assert_eq!(next[0].fact.run, "run-1");
    assert_eq!(next[0].fact.execution.as_deref(), Some("exec-1"));
    queue.consume(3);
    assert_eq!(queue.len(), total - 5);

    // Drain the rest of memory, then read and partially consume spilled rows.
    let remaining_memory = MEMORY_ENTRY_LIMIT - 5;
    let memory_entries = queue.prefix(remaining_memory).unwrap();
    assert_eq!(
        seqs(&memory_entries),
        (5..MEMORY_ENTRY_LIMIT as u64).collect::<Vec<_>>()
    );
    queue.consume(remaining_memory);
    assert_eq!(queue.len(), 6);

    let spilled_head = queue.prefix(3).unwrap();
    assert_eq!(
        seqs(&spilled_head),
        vec![
            MEMORY_ENTRY_LIMIT as u64,
            MEMORY_ENTRY_LIMIT as u64 + 1,
            MEMORY_ENTRY_LIMIT as u64 + 2,
        ]
    );
    assert_eq!(
        spilled_head[0].fact.source.summary,
        format!("summary-{MEMORY_ENTRY_LIMIT}")
    );
    assert_eq!(seqs(&queue.prefix(3).unwrap()), seqs(&spilled_head));
    queue.consume(1);
    assert_eq!(queue.len(), 5);

    let spilled_tail = queue.prefix(5).unwrap();
    assert_eq!(
        seqs(&spilled_tail),
        ((MEMORY_ENTRY_LIMIT as u64 + 1)..=(total as u64 - 1)).collect::<Vec<_>>()
    );
    queue.consume(5);
    assert_eq!(queue.len(), 0);

    // The already-created spill keeps accepting entries after draining.
    queue.push(entry(100, "after-drain")).unwrap();
    assert_eq!(seqs(&queue.prefix(1).unwrap()), vec![100]);
}

#[test]
fn unsupported_source_kind_fails_without_advancing() {
    let mut queue = Queue::default();
    for seq in 0..MEMORY_ENTRY_LIMIT as u64 {
        queue.push(entry(seq, "ok")).unwrap();
    }

    let error = queue.push(unsupported_entry(64)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(queue.len(), MEMORY_ENTRY_LIMIT);

    // Unsupported kinds are rejected even while entries still fit in memory.
    let mut small = Queue::default();
    assert!(small.push(unsupported_entry(0)).is_err());
    assert_eq!(small.len(), 0);
    assert!(small.prefix(1).unwrap().is_empty());

    // A failed append leaves no hole in the spilled stream.
    queue.push(entry(64, "after-failure")).unwrap();
    assert_eq!(queue.len(), MEMORY_ENTRY_LIMIT + 1);
    assert!(queue.push(unsupported_entry(65)).is_err());
    assert_eq!(queue.len(), MEMORY_ENTRY_LIMIT + 1);

    let all = queue.prefix(MEMORY_ENTRY_LIMIT + 1).unwrap();
    assert_eq!(seqs(&all), (0..=64).collect::<Vec<_>>());
    assert_eq!(all[64].fact.source.summary, "after-failure");

    // A failed push does not let consumption pass the last prefix boundary.
    queue.consume(MEMORY_ENTRY_LIMIT - 1);
    assert_eq!(queue.len(), 2);
    assert!(queue.push(unsupported_entry(65)).is_err());
    let tail = queue.prefix(2).unwrap();
    assert_eq!(seqs(&tail), vec![63, 64]);
    queue.consume(2);
    assert_eq!(queue.len(), 0);

    queue.push(entry(65, "after-drain")).unwrap();
    assert_eq!(seqs(&queue.prefix(1).unwrap()), vec![65]);
}

#[test]
fn failed_prefix_read_preserves_appends_and_concurrent_arrivals_without_duplicates() {
    let mut inbox = super::Inbox::default();
    let file = tempfile::NamedTempFile::new().unwrap();
    let write_only = std::fs::OpenOptions::new()
        .write(true)
        .open(file.path())
        .unwrap();
    inbox.set_empty_spill(write_only);
    inbox.push(entry(1, "first")).unwrap();
    inbox.push(entry(2, "second")).unwrap();
    let (queue, rows) = inbox.detach();
    inbox.push(entry(3, "concurrent")).unwrap();
    assert!(inbox.restore(queue.prepare(rows, 3)).is_err());
    assert_eq!(inbox.len(), 3);
    inbox.ready.spill.as_mut().unwrap().file = file.reopen().unwrap();
    let (queue, rows) = inbox.detach();
    let prefix = inbox.restore(queue.prepare(rows, 3)).unwrap();
    assert_eq!(seqs(&prefix), [1, 2, 3]);
    inbox.consume(3);
    assert_eq!(inbox.len(), 0);
}

#[test]
fn consume_requires_prefix_and_allows_partial_consumption() {
    let mut queue = Queue::default();
    for seq in 0..5 {
        queue.push(entry(seq, "entry")).unwrap();
    }

    queue.consume(3);
    assert_eq!(queue.len(), 5);

    let first = queue.prefix(3).unwrap();
    assert_eq!(seqs(&first), vec![0, 1, 2]);
    queue.consume(4);
    assert_eq!(queue.len(), 5);
    queue.consume(0);
    assert_eq!(queue.len(), 5);

    queue.consume(1);
    assert_eq!(queue.len(), 4);
    let second = queue.prefix(1).unwrap();
    assert_eq!(seqs(&second), vec![1]);
    queue.consume(2);
    assert_eq!(queue.len(), 2);

    queue.consume(1);
    assert_eq!(queue.len(), 2);
    let tail = queue.prefix(5).unwrap();
    assert_eq!(seqs(&tail), vec![3, 4]);
    queue.consume(5);
    assert_eq!(queue.len(), 2);
    queue.consume(2);
    assert_eq!(queue.len(), 0);
}

#[test]
fn spilled_details_are_bounded_and_redacted() {
    let mut queue = Queue::default();
    for seq in 0..MEMORY_ENTRY_LIMIT as u64 {
        queue.push(entry(seq, "memory")).unwrap();
    }

    let mut spilled = entry(MEMORY_ENTRY_LIMIT as u64, "placeholder");
    spilled.fact.source.summary = "中".repeat(MAX_SUMMARY_BYTES / 3);
    spilled.fact.run = "y".repeat(MAX_IDENTIFIER_BYTES + 1);
    assert!(queue.push(spilled.clone()).is_err());
    spilled.fact.run = "y".repeat(MAX_IDENTIFIER_BYTES);
    spilled.fact.execution = None;
    spilled.fact.urgent = true;
    queue.push(spilled.clone()).unwrap();
    assert_eq!(
        queue.prefix(MEMORY_ENTRY_LIMIT).unwrap().len(),
        MEMORY_ENTRY_LIMIT
    );
    queue.consume(MEMORY_ENTRY_LIMIT);
    let tail = queue.prefix(1).unwrap();
    assert_eq!(tail[0].seq, spilled.seq);
    assert_eq!(tail[0].fact, spilled.fact);
}
