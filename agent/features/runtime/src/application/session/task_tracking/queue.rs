//! Ordered queue of tracking facts with bounded in-memory details and an
//! anonymous-file spill for older entries.

mod codec;
mod constants;

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use super::Entry;
use codec::{decode, encode, validate};
use constants::{MAX_RECORD_BYTES, MEMORY_ENTRY_LIMIT};

/// Producers only append to memory. One drain owns the file while it writes
/// a detached batch and reads the next prefix. Count detached rows against
/// the same limit until they are returned or the entire window is revoked.
#[derive(Default)]
pub(super) struct Inbox {
    pending: Vec<Entry>,
    ready: Queue,
    detached: usize,
}

impl Inbox {
    pub(super) fn push(&mut self, entry: Entry) -> io::Result<()> {
        validate(&entry)?;
        self.pending.push(entry);
        Ok(())
    }

    pub(super) fn len(&self) -> usize {
        self.pending.len() + self.ready.len() + self.detached
    }

    pub(super) fn detach(&mut self) -> (Queue, Vec<Entry>) {
        self.detached = self.len();
        (
            std::mem::take(&mut self.ready),
            std::mem::take(&mut self.pending),
        )
    }

    pub(super) fn restore(&mut self, mut batch: Prepared) -> io::Result<Vec<Entry>> {
        self.ready = batch.queue;
        self.detached = 0;
        if !batch.unwritten.is_empty() {
            batch.unwritten.append(&mut self.pending);
            self.pending = batch.unwritten;
        }
        batch.entries
    }

    pub(super) fn consume(&mut self, count: usize) {
        self.ready.consume(count);
    }

    #[cfg(test)]
    pub(super) fn set_empty_spill(&mut self, file: File) {
        assert_eq!(self.detached + self.ready.len(), 0);
        self.ready.spill = Some(Spill::new(file));
    }

    #[cfg(test)]
    pub(super) fn spilled(&self) -> bool {
        self.ready.spill.is_some()
    }
}

/// A failed append leaves the successful prefix in `queue` and returns the
/// failed row and its successors to the front of the producer inbox.
pub(super) struct Prepared {
    queue: Queue,
    unwritten: Vec<Entry>,
    entries: io::Result<Vec<Entry>>,
}

#[derive(Default)]
pub(super) struct Queue {
    memory: VecDeque<Entry>,
    spill: Option<Spill>,
    /// Number of entries at the queue head that a prefix read has exposed.
    seen: usize,
}

impl Queue {
    pub(super) fn requires_io(&self, incoming: usize) -> bool {
        self.spill.is_some() || self.memory.len() + incoming > MEMORY_ENTRY_LIMIT
    }

    pub(super) fn prepare(mut self, incoming: Vec<Entry>, count: usize) -> Prepared {
        let mut rows = incoming.into_iter();
        while let Some(entry) = rows.next() {
            // Inbox validated the row before accepting it. Keep ownership until
            // the append succeeds, including a partial write of this record.
            if self.requires_io(1) {
                if let Err(error) = self.push_spilled(entry.clone()) {
                    return Prepared {
                        queue: self,
                        unwritten: std::iter::once(entry).chain(rows).collect(),
                        entries: Err(error),
                    };
                }
            } else {
                self.memory.push_back(entry);
            }
        }
        let entries = self.prefix(count);
        Prepared {
            queue: self,
            unwritten: Vec::new(),
            entries,
        }
    }

    #[cfg(test)]
    fn push(&mut self, entry: Entry) -> io::Result<()> {
        validate(&entry)?;
        let prepared = std::mem::take(self).prepare(vec![entry], 0);
        *self = prepared.queue;
        prepared.entries.map(|_| ())
    }

    /// Returns up to `count` head entries without consuming them. Repeated
    /// calls are allowed and never move the consumption boundary.
    pub(super) fn prefix(&mut self, count: usize) -> io::Result<Vec<Entry>> {
        let available = self.len().min(count);
        if available == 0 {
            return Ok(Vec::new());
        }

        let mut entries = Vec::with_capacity(available);
        let from_memory = available.min(self.memory.len());
        entries.extend(self.memory.iter().take(from_memory).cloned());

        let spill_count = available - entries.len();
        if spill_count > 0 {
            let Some(spill) = self.spill.as_mut() else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "tracking queue spill is missing",
                ));
            };
            entries.extend(spill.read_pending(spill_count)?);
        }

        if entries.len() != available {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "tracking queue spill is shorter than expected",
            ));
        }
        self.seen = self.seen.max(entries.len());
        Ok(entries)
    }

    /// Consumes up to `count` entries from the head. It never advances past
    /// the entries already returned by `prefix` and never fails.
    pub(super) fn consume(&mut self, count: usize) {
        if count == 0 || count > self.seen || count > self.len() {
            return;
        }

        let from_memory = count.min(self.memory.len());
        self.memory.drain(..from_memory).for_each(drop);
        let mut consumed = from_memory;

        let remaining = count - from_memory;
        if remaining > 0 {
            if let Some(spill) = self.spill.as_mut() {
                let take = remaining.min(spill.record_lengths.len());
                for _ in 0..take {
                    if let Some(length) = spill.record_lengths.pop_front() {
                        spill.read_offset += 4 + u64::from(length);
                        consumed += 1;
                    }
                }
            }
        }
        self.seen = self.seen.saturating_sub(consumed);
        if self
            .spill
            .as_ref()
            .is_some_and(|spill| spill.record_lengths.is_empty())
        {
            self.spill = None;
        }
    }

    pub(super) fn len(&self) -> usize {
        self.memory.len()
            + self
                .spill
                .as_ref()
                .map_or(0, |spill| spill.record_lengths.len())
    }

    fn push_spilled(&mut self, entry: Entry) -> io::Result<()> {
        let payload = encode(entry)?;
        if let Some(mut spill) = self.spill.take() {
            let result = spill.append(&payload);
            self.spill = Some(spill);
            return result;
        }
        let mut spill = Spill::new(tempfile::tempfile()?);
        spill.append(&payload)?;
        self.spill = Some(spill);
        Ok(())
    }
}

struct Spill {
    file: File,
    read_offset: u64,
    write_offset: u64,
    /// Payload lengths of the written entries that are not consumed yet.
    record_lengths: VecDeque<u32>,
}

impl Spill {
    fn new(file: File) -> Self {
        Self {
            file,
            read_offset: 0,
            write_offset: 0,
            record_lengths: VecDeque::new(),
        }
    }

    fn append(&mut self, payload: &[u8]) -> io::Result<()> {
        if payload.len() > MAX_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tracking queue record exceeds bounded size",
            ));
        }
        let start = self.write_offset;
        let result = (|| -> io::Result<()> {
            self.file.seek(SeekFrom::Start(start))?;
            self.file.write_all(&(payload.len() as u32).to_le_bytes())?;
            self.file.write_all(payload)?;
            Ok(())
        })();
        if let Err(error) = result {
            let _ = self.file.set_len(start);
            return Err(error);
        }
        self.write_offset = start + 4 + payload.len() as u64;
        self.record_lengths.push_back(payload.len() as u32);
        Ok(())
    }

    fn read_pending(&mut self, count: usize) -> io::Result<Vec<Entry>> {
        let lengths: Vec<u32> = self.record_lengths.iter().take(count).copied().collect();
        if lengths.len() < count {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "tracking queue spill has fewer entries than expected",
            ));
        }

        let mut entries = Vec::with_capacity(count);
        let mut offset = self.read_offset;
        for length in lengths {
            let expected = length as usize;
            if expected > MAX_RECORD_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "tracking queue spill recorded an oversized entry",
                ));
            }
            self.file.seek(SeekFrom::Start(offset))?;
            let mut header = [0_u8; 4];
            self.file.read_exact(&mut header)?;
            let actual = u32::from_le_bytes(header) as usize;
            if actual != expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "tracking queue spill entry length mismatch",
                ));
            }
            let mut payload = vec![0_u8; actual];
            self.file.read_exact(&mut payload)?;
            entries.push(decode(&payload)?);
            offset += 4 + actual as u64;
        }
        Ok(entries)
    }
}
