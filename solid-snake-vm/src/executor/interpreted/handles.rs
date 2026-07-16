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
pub const IO_STATUS_NOT_FOUND: i64 = 2;
pub const IO_STATUS_PERMISSION: i64 = 3;
pub const IO_STATUS_OTHER: i64 = 4;

/// What kind of resource a slot holds, checked so an operation meant for one kind fails cleanly
/// on another (a socket read on a file handle, later a recv on a listener).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    File,
}

/// The backing resource of an open handle. `RealFile` owns an OS file. The virtual variants back
/// the scripted filesystem: reads walk a snapshot taken at open, writes buffer until close so the
/// virtual filesystem stays consistent if a program abandons a half-written file.
#[derive(Debug)]
pub enum Resource {
    RealFile(fs::File),
    VirtualRead { data: Vec<u8>, pos: usize },
    VirtualWrite { path: String, buffer: Vec<u8> },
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
    Virtual(HashMap<String, Vec<u8>>),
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
            FileSystem::Virtual(files) => {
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
            FileSystem::Virtual(files) => files.contains_key(path),
            FileSystem::Denied => false,
        }
    }

    /// Backend-specific close: a virtual write commits its buffer to the map, everything else
    /// just drops.
    pub fn close(&mut self, resource: Resource) {
        if let (FileSystem::Virtual(files), Resource::VirtualWrite { path, buffer }) =
            (&mut *self, resource)
        {
            files.insert(path, buffer);
        }
    }
}

impl Resource {
    /// Read up to `max` bytes from the current position. Ok(empty) is end of file. The v1
    /// backends always complete inline (the Ready/Pending contract permits Pending, no backend
    /// emits it yet).
    pub fn read(&mut self, max: usize) -> Result<Vec<u8>, i64> {
        match self {
            Resource::RealFile(file) => {
                let mut buf = vec![0u8; max];
                let n = file.read(&mut buf).map_err(io_error_status)?;
                buf.truncate(n);
                Ok(buf)
            }
            Resource::VirtualRead { data, pos } => {
                let end = (*pos + max).min(data.len());
                let chunk = data[*pos..end].to_vec();
                *pos = end;
                Ok(chunk)
            }
            Resource::VirtualWrite { .. } => Err(IO_STATUS_OTHER),
        }
    }

    /// Append bytes at the current position, returning the count written.
    pub fn write(&mut self, bytes: &[u8]) -> Result<usize, i64> {
        match self {
            Resource::RealFile(file) => file.write(bytes).map_err(io_error_status),
            Resource::VirtualWrite { buffer, .. } => {
                buffer.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            Resource::VirtualRead { .. } => Err(IO_STATUS_OTHER),
        }
    }

    /// Whether an operation on this resource would complete now. File resources are always
    /// ready (regular files have no OS-level readiness), which is what makes `poll` trivial for
    /// them. Socket resources make this real later.
    pub fn is_ready(&self) -> bool {
        true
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
            Resource::VirtualWrite { .. } => Err(IO_STATUS_OTHER),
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
            },
        );
        table.remove(first, HandleKind::File).expect("close");
        let second = table.insert(
            HandleKind::File,
            Resource::VirtualRead {
                data: b"b".to_vec(),
                pos: 0,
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
        let mut fs = FileSystem::Virtual(HashMap::new());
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
        let mut fs = FileSystem::Virtual(files);
        let mut r = fs.open("f", FILE_MODE_READ).expect("open");
        assert_eq!(r.read(4).expect("chunk"), b"abcd");
        assert_eq!(r.read(4).expect("chunk"), b"ef");
        assert_eq!(r.read(4).expect("eof"), b"");
    }
}
