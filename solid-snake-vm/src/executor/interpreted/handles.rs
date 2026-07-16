//! The host-side handle table: what an I/O handle denotes, and whether it is still valid.
//!
//! Language code holds a handle as an opaque Int (wrapped in a prelude type such as `File`). The
//! Int packs a slot index and a generation counter, slotmap-style. Closing a slot bumps its
//! generation, so a stale handle kept after close fails as a clean recoverable error instead of
//! reaching whatever resource was allocated into the reused slot (the fd-reuse ABA bug, designed
//! out). The kind check makes using the wrong operation on a handle a clean error too.
//!
//! Validity lives here, beneath everything a program can reach, because it is part of the
//! sandbox: a forged or stale Int must fail no matter what language code does. What a ready
//! handle *means* (which task resumes, which state advances) is language-side scheduler state and
//! deliberately not represented here.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, Write};

/// Status codes for the fallible I/O builtins, following the recoverable-status convention
/// (0 = ok, 1 = pending, 2+ = error kinds a prelude wrapper maps to `Error` variants).
pub const IO_STATUS_OK: i64 = 0;
pub const IO_STATUS_PENDING: i64 = 1;
pub const IO_STATUS_NOT_FOUND: i64 = 2;
pub const IO_STATUS_PERMISSION: i64 = 3;
pub const IO_STATUS_OTHER: i64 = 4;

/// What kind of entry a slot holds, checked so an operation meant for one kind fails cleanly on
/// another (fetching a result from a file handle, reading a file through an op handle).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    /// A long-lived resource: an open file, later a socket or listener.
    File,
    /// One I/O operation in flight: created when a call reports Pending, waited on by `poll`,
    /// consumed by the result fetch. The libuv request to the resource's handle.
    Op,
}

/// The backing state of a live handle. `RealFile` owns an OS file. The virtual variants back the
/// scripted filesystem: reads walk a snapshot taken at open, writes buffer until close so the
/// virtual filesystem stays consistent if a program abandons a half-written file. `pend_next` on a
/// virtual read scripts the Pending path: that many reads report Pending before completing, so the
/// full op flow (Pending, poll, fetch) is testable without a real async backend. `Op` is an
/// operation in flight, held in the same table under its own kind.
#[derive(Debug)]
pub enum Resource {
    RealFile(fs::File),
    VirtualRead { data: Vec<u8>, pos: usize, pend_next: u32 },
    VirtualWrite { path: String, buffer: Vec<u8> },
    Op(OpState),
}

/// One pending operation: which resource it runs against, what it does, and its buffered outcome
/// once it completes. The op holds everything needed to be advanced by `poll` and drained by the
/// fetch, so completion-shaped backends (a thread pool, io_uring) later fill `outcome` from their
/// completion events instead.
#[derive(Debug)]
pub struct OpState {
    pub resource: i64,
    pub action: OpAction,
    pub outcome: Option<OpOutcome>,
}

/// What a pending op does when advanced.
#[derive(Debug)]
pub enum OpAction {
    FileRead { max: usize },
    FileWrite { data: Vec<u8> },
}

/// A completed op's buffered result, fetched exactly once.
#[derive(Debug)]
pub enum OpOutcome {
    Bytes(Vec<u8>),
    Count(u64),
    Failed(i64),
}

/// One step of an operation against a resource: it completed now, or it would block.
pub enum Step<T> {
    Ready(T),
    Pending,
}

#[derive(Debug)]
struct Slot {
    generation: u32,
    entry: Option<(HandleKind, Resource)>,
}

/// The table itself. Slot indices are reused, generations are not, so every handle value issued
/// over a program's lifetime is distinct.
#[derive(Debug, Default)]
pub struct HandleTable {
    slots: Vec<Slot>,
    free: Vec<usize>,
}

/// Pack a slot index and generation into the opaque Int language code holds. The generation sits
/// in the upper bits, kept below the sign bit so the value stays a positive Int in the language.
fn pack(index: usize, generation: u32) -> i64 {
    ((generation as i64) << 32) | index as i64
}

fn unpack(handle: i64) -> (usize, u32) {
    ((handle & 0xFFFF_FFFF) as usize, (handle >> 32) as u32)
}

impl HandleTable {
    /// Insert a resource, returning the packed handle for language code.
    pub fn insert(&mut self, kind: HandleKind, resource: Resource) -> i64 {
        match self.free.pop() {
            Some(index) => {
                let slot = &mut self.slots[index];
                slot.entry = Some((kind, resource));
                pack(index, slot.generation)
            }
            None => {
                self.slots.push(Slot {
                    generation: 0,
                    entry: Some((kind, resource)),
                });
                pack(self.slots.len() - 1, 0)
            }
        }
    }

    /// The live resource a handle denotes, or an I/O status code when the handle is stale, was
    /// never issued, or holds a different kind. Never panics and never traps: a bad handle is a
    /// recoverable error by design.
    pub fn get_mut(&mut self, handle: i64, kind: HandleKind) -> Result<&mut Resource, i64> {
        let (index, generation) = unpack(handle);
        match self.slots.get_mut(index) {
            Some(slot) if slot.generation == generation => match &mut slot.entry {
                Some((k, resource)) if *k == kind => Ok(resource),
                _ => Err(IO_STATUS_OTHER),
            },
            _ => Err(IO_STATUS_OTHER),
        }
    }

    /// Close a handle: remove the resource and bump the generation so the handle value is dead
    /// forever. Returns the resource for backend-specific cleanup (a virtual write commits its
    /// buffer). Closing a stale handle is the same recoverable error as using one.
    pub fn remove(&mut self, handle: i64, kind: HandleKind) -> Result<Resource, i64> {
        let (index, generation) = unpack(handle);
        match self.slots.get_mut(index) {
            Some(slot) if slot.generation == generation => match slot.entry.take() {
                Some((k, resource)) if k == kind => {
                    slot.generation = slot.generation.wrapping_add(1);
                    self.free.push(index);
                    Ok(resource)
                }
                other => {
                    slot.entry = other;
                    Err(IO_STATUS_OTHER)
                }
            },
            _ => Err(IO_STATUS_OTHER),
        }
    }

    /// Materialize an operation that reported Pending, returning its op handle for `__last_op`.
    pub fn insert_op(&mut self, resource: i64, action: OpAction) -> i64 {
        self.insert(
            HandleKind::Op,
            Resource::Op(OpState {
                resource,
                action,
                outcome: None,
            }),
        )
    }

    /// Drive one op a step forward, returning whether it is now completed. Ops against inline
    /// backends complete on the first advance. A completion-shaped backend (thread pool, io_uring)
    /// instead fills the outcome from its completion events, and this becomes a lookup. A closed
    /// or stale underlying resource completes the op with that error, so a pending op never
    /// outlives its resource silently.
    pub fn advance_op(&mut self, op_handle: i64) -> Result<bool, i64> {
        // Read the op's coordinates first, then run the action against the resource, then write
        // the outcome back, keeping each table borrow disjoint.
        let (resource_handle, action_read_max, action_write) =
            match self.get_mut(op_handle, HandleKind::Op)? {
                Resource::Op(op) => {
                    if op.outcome.is_some() {
                        return Ok(true);
                    }
                    match &op.action {
                        OpAction::FileRead { max } => (op.resource, Some(*max), None),
                        OpAction::FileWrite { data } => (op.resource, None, Some(data.clone())),
                    }
                }
                _ => return Err(IO_STATUS_OTHER),
            };

        let outcome = match self.get_mut(resource_handle, HandleKind::File) {
            Ok(resource) => {
                if let Some(max) = action_read_max {
                    match resource.read(max) {
                        Ok(Step::Ready(bytes)) => Some(OpOutcome::Bytes(bytes)),
                        Ok(Step::Pending) => None,
                        Err(code) => Some(OpOutcome::Failed(code)),
                    }
                } else if let Some(data) = action_write {
                    match resource.write(&data) {
                        Ok(Step::Ready(n)) => Some(OpOutcome::Count(n as u64)),
                        Ok(Step::Pending) => None,
                        Err(code) => Some(OpOutcome::Failed(code)),
                    }
                } else {
                    Some(OpOutcome::Failed(IO_STATUS_OTHER))
                }
            }
            Err(code) => Some(OpOutcome::Failed(code)),
        };

        let completed = outcome.is_some();
        if let Ok(Resource::Op(op)) = self.get_mut(op_handle, HandleKind::Op) {
            if op.outcome.is_none() {
                op.outcome = outcome;
            }
        }
        Ok(completed)
    }

    /// Consume a completed op, returning its outcome. Fetching an op that has not completed, was
    /// already fetched, or never existed is the usual recoverable error.
    pub fn take_op_outcome(&mut self, op_handle: i64) -> Result<OpOutcome, i64> {
        match self.get_mut(op_handle, HandleKind::Op)? {
            Resource::Op(op) if op.outcome.is_some() => {}
            _ => return Err(IO_STATUS_OTHER),
        }
        match self.remove(op_handle, HandleKind::Op)? {
            Resource::Op(OpState {
                outcome: Some(outcome),
                ..
            }) => Ok(outcome),
            _ => Err(IO_STATUS_OTHER),
        }
    }

    /// Whether a handle is live, regardless of kind. Used by `poll` to reject stale entries.
    pub fn is_live(&self, handle: i64) -> bool {
        let (index, generation) = unpack(handle);
        matches!(
            self.slots.get(index),
            Some(slot) if slot.generation == generation && slot.entry.is_some()
        )
    }

    /// Live handle count, for leak checks in tests.
    pub fn live_count(&self) -> usize {
        self.slots.iter().filter(|s| s.entry.is_some()).count()
    }
}

/// The filesystem capability: where file handles come from. `Real` opens host files (the CLI
/// wires this), `Virtual` is an in-memory map (tests, and a wasm build that wants scripted
/// files), `Denied` refuses everything and is the default, so an embedder must opt in before a
/// program can reach any filesystem at all.
#[derive(Debug)]
pub enum FileSystem {
    Real,
    Virtual {
        files: HashMap<String, Vec<u8>>,
        /// How many times each opened read pends before completing. Zero completes inline like the
        /// real backend. Nonzero scripts the Pending path end to end for tests.
        pend_reads: u32,
    },
    Denied,
}

/// Open mode for `__file_open`: read an existing file, or write (create or truncate).
pub const FILE_MODE_READ: i64 = 0;
pub const FILE_MODE_WRITE: i64 = 1;

impl FileSystem {
    /// Open a file into a resource, or an I/O status code.
    pub fn open(&mut self, path: &str, mode: i64) -> Result<Resource, i64> {
        match self {
            FileSystem::Real => {
                let file = if mode == FILE_MODE_WRITE {
                    fs::File::create(path)
                } else {
                    fs::File::open(path)
                };
                file.map(Resource::RealFile).map_err(io_error_status)
            }
            FileSystem::Virtual { files, pend_reads } => {
                if mode == FILE_MODE_WRITE {
                    Ok(Resource::VirtualWrite {
                        path: path.to_string(),
                        buffer: Vec::new(),
                    })
                } else {
                    files
                        .get(path)
                        .map(|data| Resource::VirtualRead {
                            data: data.clone(),
                            pos: 0,
                            pend_next: *pend_reads,
                        })
                        .ok_or(IO_STATUS_NOT_FOUND)
                }
            }
            FileSystem::Denied => Err(IO_STATUS_PERMISSION),
        }
    }

    /// Whether a file exists. Total: a denied filesystem simply has no files.
    pub fn exists(&self, path: &str) -> bool {
        match self {
            FileSystem::Real => std::path::Path::new(path).exists(),
            FileSystem::Virtual { files, .. } => files.contains_key(path),
            FileSystem::Denied => false,
        }
    }

    /// Backend-specific close: a virtual write commits its buffer to the map, everything else
    /// just drops.
    pub fn close(&mut self, resource: Resource) {
        if let (FileSystem::Virtual { files, .. }, Resource::VirtualWrite { path, buffer }) =
            (&mut *self, resource)
        {
            files.insert(path, buffer);
        }
    }
}

impl Resource {
    /// Read up to `max` bytes from the current position. Ready(empty) is end of file. Pending
    /// means the caller materializes an op to wait on. The real backend completes inline today; a
    /// scripted virtual read pends its configured count first, so the op path is testable.
    pub fn read(&mut self, max: usize) -> Result<Step<Vec<u8>>, i64> {
        match self {
            Resource::RealFile(file) => {
                let mut buf = vec![0u8; max];
                let n = file.read(&mut buf).map_err(io_error_status)?;
                buf.truncate(n);
                Ok(Step::Ready(buf))
            }
            Resource::VirtualRead { data, pos, pend_next } => {
                if *pend_next > 0 {
                    *pend_next -= 1;
                    return Ok(Step::Pending);
                }
                let end = (*pos + max).min(data.len());
                let chunk = data[*pos..end].to_vec();
                *pos = end;
                Ok(Step::Ready(chunk))
            }
            Resource::VirtualWrite { .. } | Resource::Op(_) => Err(IO_STATUS_OTHER),
        }
    }

    /// Append bytes at the current position, returning the count written.
    pub fn write(&mut self, bytes: &[u8]) -> Result<Step<usize>, i64> {
        match self {
            Resource::RealFile(file) => file
                .write(bytes)
                .map(Step::Ready)
                .map_err(io_error_status),
            Resource::VirtualWrite { buffer, .. } => {
                buffer.extend_from_slice(bytes);
                Ok(Step::Ready(bytes.len()))
            }
            Resource::VirtualRead { .. } | Resource::Op(_) => Err(IO_STATUS_OTHER),
        }
    }

    /// Rewind, used nowhere yet but cheap to keep the seek story honest for `RealFile`.
    #[allow(dead_code)]
    fn rewind(&mut self) -> Result<(), i64> {
        match self {
            Resource::RealFile(file) => {
                file.rewind().map_err(io_error_status).map(|_| ())
            }
            Resource::VirtualRead { pos, .. } => {
                *pos = 0;
                Ok(())
            }
            Resource::VirtualWrite { .. } | Resource::Op(_) => Err(IO_STATUS_OTHER),
        }
    }
}

fn io_error_status(e: std::io::Error) -> i64 {
    match e.kind() {
        std::io::ErrorKind::NotFound => IO_STATUS_NOT_FOUND,
        std::io::ErrorKind::PermissionDenied => IO_STATUS_PERMISSION,
        _ => IO_STATUS_OTHER,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_handle_fails_cleanly_after_reuse() {
        // Close a handle, reopen into the same slot, and check the old handle cannot reach the
        // new resource: the generation moved on.
        let mut table = HandleTable::default();
        let first = table.insert(
            HandleKind::File,
            Resource::VirtualRead {
                data: b"a".to_vec(),
                pos: 0,
                pend_next: 0,
            },
        );
        table.remove(first, HandleKind::File).expect("close");
        let second = table.insert(
            HandleKind::File,
            Resource::VirtualRead {
                data: b"b".to_vec(),
                pos: 0,
                pend_next: 0,
            },
        );
        assert_ne!(first, second, "reused slot must issue a distinct handle");
        assert!(table.get_mut(first, HandleKind::File).is_err());
        assert!(table.get_mut(second, HandleKind::File).is_ok());
        assert!(table.remove(first, HandleKind::File).is_err());
    }

    #[test]
    fn forged_handles_fail_cleanly() {
        let mut table = HandleTable::default();
        assert!(table.get_mut(0, HandleKind::File).is_err());
        assert!(table.get_mut(-1, HandleKind::File).is_err());
        assert!(table.get_mut(123456789, HandleKind::File).is_err());
        assert!(!table.is_live(42));
    }

    #[test]
    fn virtual_write_commits_on_close() {
        let mut fs = FileSystem::Virtual {
            files: HashMap::new(),
            pend_reads: 0,
        };
        let mut resource = fs.open("out.txt", FILE_MODE_WRITE).expect("open");
        resource.write(b"hello").expect("write");
        fs.close(resource);
        let reread = fs.open("out.txt", FILE_MODE_READ).expect("reopen");
        match reread {
            Resource::VirtualRead { data, .. } => assert_eq!(data, b"hello"),
            other => panic!("unexpected resource: {other:?}"),
        }
    }

    #[test]
    fn virtual_read_walks_chunks_to_eof() {
        let mut files = HashMap::new();
        files.insert("f".to_string(), b"abcdef".to_vec());
        let mut fs = FileSystem::Virtual {
            files,
            pend_reads: 0,
        };
        let mut r = fs.open("f", FILE_MODE_READ).expect("open");
        let chunk = |s: Step<Vec<u8>>| match s {
            Step::Ready(b) => b,
            Step::Pending => panic!("unexpected pending"),
        };
        assert_eq!(chunk(r.read(4).expect("chunk")), b"abcd");
        assert_eq!(chunk(r.read(4).expect("chunk")), b"ef");
        assert_eq!(chunk(r.read(4).expect("eof")), b"");
    }

    #[test]
    fn pending_op_advances_and_fetches_once() {
        // A scripted read pends once: the op advances to completion, fetches exactly once, and
        // the op handle dies on fetch.
        let mut files = HashMap::new();
        files.insert("f".to_string(), b"abc".to_vec());
        let mut fs = FileSystem::Virtual {
            files,
            pend_reads: 1,
        };
        let mut table = HandleTable::default();
        let resource = fs.open("f", FILE_MODE_READ).expect("open");
        let file = table.insert(HandleKind::File, resource);

        let step = match table.get_mut(file, HandleKind::File).expect("live") {
            r => r.read(8).expect("read"),
        };
        assert!(matches!(step, Step::Pending), "first read pends");
        let op = table.insert_op(file, OpAction::FileRead { max: 8 });

        assert!(table.advance_op(op).expect("advance"), "advance completes");
        match table.take_op_outcome(op).expect("fetch") {
            OpOutcome::Bytes(b) => assert_eq!(b, b"abc"),
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(table.take_op_outcome(op).is_err(), "second fetch is stale");
        assert_eq!(table.live_count(), 1, "only the file handle survives");
    }

    #[test]
    fn op_against_closed_resource_completes_with_error() {
        let mut files = HashMap::new();
        files.insert("f".to_string(), b"abc".to_vec());
        let mut fs = FileSystem::Virtual {
            files,
            pend_reads: 1,
        };
        let mut table = HandleTable::default();
        let resource = fs.open("f", FILE_MODE_READ).expect("open");
        let file = table.insert(HandleKind::File, resource);
        let op = table.insert_op(file, OpAction::FileRead { max: 8 });
        table.remove(file, HandleKind::File).expect("close");

        assert!(table.advance_op(op).expect("advance"), "completes with error");
        match table.take_op_outcome(op).expect("fetch") {
            OpOutcome::Failed(code) => assert_eq!(code, IO_STATUS_OTHER),
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
}
