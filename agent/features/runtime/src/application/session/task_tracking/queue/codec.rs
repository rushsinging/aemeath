//! The anonymous spill contains the exact projected facts. Losing part of a
//! source ID or summary here would make a replay differ from an in-memory read.
use super::super::{Entry, Fact};
use super::constants::*;
use serde::{Deserialize, Serialize};
use std::io;
use task::tracking::{Source, SourceKind};

#[derive(Serialize, Deserialize)]
enum Kind {
    User,
    Report,
    Edit,
    Agent,
}

#[derive(Serialize, Deserialize)]
struct Record {
    seq: u64,
    kind: Kind,
    event: String,
    summary: String,
    run: String,
    execution: Option<String>,
    urgent: bool,
}

fn kind(value: &SourceKind) -> io::Result<Kind> {
    match value {
        SourceKind::UserRequest => Ok(Kind::User),
        SourceKind::ModelReport => Ok(Kind::Report),
        SourceKind::EditSucceeded => Ok(Kind::Edit),
        SourceKind::AgentExited => Ok(Kind::Agent),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported tracking source",
        )),
    }
}

pub(super) fn validate(entry: &Entry) -> io::Result<()> {
    let fact = &entry.fact;
    kind(&fact.source.kind)?;
    if fact.run.len() > MAX_IDENTIFIER_BYTES
        || fact
            .execution
            .as_ref()
            .is_some_and(|id| id.len() > MAX_IDENTIFIER_BYTES)
        || fact.source.event.len() > MAX_EVENT_BYTES
        || fact.source.summary.len() > MAX_SUMMARY_BYTES
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized tracking fact",
        ));
    }
    Ok(())
}

pub(super) fn encode(entry: Entry) -> io::Result<Vec<u8>> {
    let fact = entry.fact;
    Ok(serde_json::to_vec(&Record {
        seq: entry.seq,
        kind: kind(&fact.source.kind)?,
        event: fact.source.event,
        summary: fact.source.summary,
        run: fact.run,
        execution: fact.execution,
        urgent: fact.urgent,
    })?)
}

pub(super) fn decode(payload: &[u8]) -> io::Result<Entry> {
    let record: Record = serde_json::from_slice(payload)?;
    let kind = match record.kind {
        Kind::User => SourceKind::UserRequest,
        Kind::Report => SourceKind::ModelReport,
        Kind::Edit => SourceKind::EditSucceeded,
        Kind::Agent => SourceKind::AgentExited,
    };
    let entry = Entry {
        seq: record.seq,
        fact: Fact {
            source: Source {
                kind,
                event: record.event,
                summary: record.summary,
            },
            run: record.run,
            execution: record.execution,
            urgent: record.urgent,
        },
    };
    validate(&entry)?;
    Ok(entry)
}
