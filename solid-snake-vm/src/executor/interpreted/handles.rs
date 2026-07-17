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
    /// A long-lived resource: an open file.
    File,
    /// A listening socket, accepting connections.
    Listener,
    /// One TCP connection.
    Connection,
    /// One I/O operation in flight: created when a call reports Pending, waited on by `poll`,
    /// consumed by the result fetch. The libuv request to the resource's handle.
    Op,
    /// A coroutine context: a saved execution state (frame stack, stack top, program counter).
    /// The neutral primitive under green threads. The reserved handle value 0 names the main
    /// context and never lives in the table.
    Context,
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
    #[cfg(not(target_family = "wasm"))]
    RealListener(mio::net::TcpListener),
    #[cfg(not(target_family = "wasm"))]
    RealStream(mio::net::TcpStream),
    /// A scripted listener: each accept yields the next scripted connection, Pending when the
    /// script says so, and a drained script reports Pending forever (no one else will connect).
    VirtualListener { pending: Vec<VirtualConnSpec> },
    /// A scripted connection: reads walk the scripted incoming bytes (pending the scripted number
    /// of times first), writes are captured and committed to the network capability on close so
    /// tests can assert what the program sent.
    VirtualConn { incoming: Vec<u8>, pos: usize, pend_next: u32, sent: Vec<u8>, max_read: usize },
    Op(OpState),
    /// A suspended coroutine. `None` while the context is the one running (its state lives in the
    /// executor), `Some` while suspended. The executor's switch installs and stashes these.
    Context(Option<SavedContext>),
}

/// A context's saved execution state. Owned data, which is the whole reason stackful coroutines
/// are cheap on this VM: suspending is moving these three fields, not copying machine stacks.
#[derive(Debug)]
pub struct SavedContext {
    pub frame_stack: Vec<crate::executor::interpreted::implimentation::CallFrame>,
    pub stack_top: usize,
    pub program_counter: usize,
}

/// One scripted inbound connection for the virtual network: what it will deliver when read, and
/// how many times each read pends first.
#[derive(Debug, Clone)]
pub struct VirtualConnSpec {
    pub incoming: Vec<u8>,
    pub pend_reads: u32,
    /// Cap on how many bytes a single read returns (0 means unlimited). Scripts chunked arrival:
    /// a request split across reads exercises streaming parsers the whole-buffer path cannot.
    pub max_read: usize,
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
    Accept,
    Recv { max: usize },
    Send { data: Vec<u8> },
}

/// A completed op's buffered result, fetched exactly once. `Handle` is an accepted connection,
/// fetched as an Int like any count.
#[derive(Debug)]
pub enum OpOutcome {
    Bytes(Vec<u8>),
    Count(u64),
    Handle(i64),
    Failed(i64),
}

/// One step of an operation against a resource: it completed now, it would block with nothing
/// changed (progress must come from outside, the poller), or it moved forward without completing
/// (a scripted pend was consumed, so another advance can make further progress).
pub enum Step<T> {
    Ready(T),
    Pending,
    PendingProgress,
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

/// Pack a slot index and generation into the opaque Int language code holds. The generation is
/// masked to 31 bits so the value genuinely stays a positive Int; the ABA guard therefore wraps
/// after 2^31 closes of one slot, a documented residual rather than an absolute guarantee. The
/// index is stored plus one, so no real handle is ever zero: zero is the reserved main context,
/// and the first table slot must not collide with it.
fn pack(index: usize, generation: u32) -> i64 {
    (((generation & 0x7FFF_FFFF) as i64) << 32) | (index as i64 + 1)
}

/// The inverse of `pack`. A zero low word (the main sentinel, or a forged zero) maps to an index
/// no table has, so lookups fail recoverably.
fn unpack(handle: i64) -> (usize, u32) {
    let low = (handle & 0xFFFF_FFFF) as usize;
    let index = low.checked_sub(1).unwrap_or(usize::MAX);
    (index, (handle >> 32) as u32)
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
                    slot.generation = slot.generation.wrapping_add(1) & 0x7FFF_FFFF;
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

    /// The live resource a handle denotes when its kind is any of the given ones. Ops name their
    /// resource by handle without knowing whether it is a file or a socket, so advancing accepts
    /// the plausible kinds.
    fn get_mut_any(
        &mut self,
        handle: i64,
        kinds: &[HandleKind],
    ) -> Result<&mut Resource, i64> {
        let (index, generation) = unpack(handle);
        match self.slots.get_mut(index) {
            Some(slot) if slot.generation == generation => match &mut slot.entry {
                Some((k, resource)) if kinds.contains(k) => Ok(resource),
                _ => Err(IO_STATUS_OTHER),
            },
            _ => Err(IO_STATUS_OTHER),
        }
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

/// The op's action, copied out so the table borrow can be released before touching the resource.
enum ActionPlan {
    Read { max: usize },
    Write { data: Vec<u8> },
    Accept,
}

/// What one advance did: completed the op, moved it forward without completing (another advance
/// can progress further), or left it stuck (progress must come from the poller).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advance {
    Completed,
    Progressed,
    Stuck,
}

/// Drive one op a step forward. Ops against inline backends complete on the first advance. A
/// completion-shaped backend (thread pool, io_uring) instead fills the outcome from its completion
/// events, and this becomes a lookup. A closed or stale underlying resource completes the op with
/// that error, so a pending op never outlives its resource silently. Accept needs the network
/// capability, since the accepted socket must be registered with the poller.
pub fn advance_op(
    table: &mut HandleTable,
    network: &mut Network,
    op_handle: i64,
) -> Result<Advance, i64> {
    // Read the op's coordinates first, then run the action against the resource, then write the
    // outcome back, keeping each table borrow disjoint.
    let (resource_handle, plan) = match table.get_mut(op_handle, HandleKind::Op)? {
        Resource::Op(op) => {
            if op.outcome.is_some() {
                return Ok(Advance::Completed);
            }
            let plan = match &op.action {
                OpAction::FileRead { max } | OpAction::Recv { max } => ActionPlan::Read { max: *max },
                OpAction::FileWrite { data } | OpAction::Send { data } => ActionPlan::Write {
                    data: data.clone(),
                },
                OpAction::Accept => ActionPlan::Accept,
            };
            (op.resource, plan)
        }
        _ => return Err(IO_STATUS_OTHER),
    };

    const RESOURCE_KINDS: &[HandleKind] =
        &[HandleKind::File, HandleKind::Listener, HandleKind::Connection];
    let mut progressed = false;
    let outcome = match table.get_mut_any(resource_handle, RESOURCE_KINDS) {
        Ok(resource) => match plan {
            ActionPlan::Read { max } => match resource.read(max) {
                Ok(Step::Ready(bytes)) => Some(OpOutcome::Bytes(bytes)),
                Ok(Step::Pending) => None,
                Ok(Step::PendingProgress) => {
                    progressed = true;
                    None
                }
                Err(code) => Some(OpOutcome::Failed(code)),
            },
            ActionPlan::Write { data } => match resource.write(&data) {
                Ok(Step::Ready(n)) => Some(OpOutcome::Count(n as u64)),
                Ok(Step::Pending) => None,
                Ok(Step::PendingProgress) => {
                    progressed = true;
                    None
                }
                Err(code) => Some(OpOutcome::Failed(code)),
            },
            ActionPlan::Accept => match resource.accept() {
                Ok(Step::Ready(conn)) => {
                    let handle = table.insert(HandleKind::Connection, conn);
                    if let Ok(new_conn) = table.get_mut(handle, HandleKind::Connection) {
                        network.register(handle, new_conn);
                    }
                    Some(OpOutcome::Handle(handle))
                }
                Ok(Step::Pending) => None,
                Ok(Step::PendingProgress) => {
                    progressed = true;
                    None
                }
                Err(code) => Some(OpOutcome::Failed(code)),
            },
        },
        Err(code) => Some(OpOutcome::Failed(code)),
    };

    let completed = outcome.is_some();
    if let Ok(Resource::Op(op)) = table.get_mut(op_handle, HandleKind::Op) {
        if op.outcome.is_none() {
            op.outcome = outcome;
        }
    }
    Ok(if completed {
        Advance::Completed
    } else if progressed {
        Advance::Progressed
    } else {
        Advance::Stuck
    })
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
                    return Ok(Step::PendingProgress);
                }
                let end = (*pos + max).min(data.len());
                let chunk = data[*pos..end].to_vec();
                *pos = end;
                Ok(Step::Ready(chunk))
            }
            #[cfg(not(target_family = "wasm"))]
            Resource::RealStream(stream) => {
                let mut buf = vec![0u8; max];
                match stream.read(&mut buf) {
                    Ok(n) => {
                        buf.truncate(n);
                        Ok(Step::Ready(buf))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(Step::Pending),
                    Err(e) => Err(io_error_status(e)),
                }
            }
            Resource::VirtualConn { incoming, pos, pend_next, max_read, .. } => {
                if *pend_next > 0 {
                    *pend_next -= 1;
                    return Ok(Step::PendingProgress);
                }
                let max = if *max_read > 0 { max.min(*max_read) } else { max };
                let end = (*pos + max).min(incoming.len());
                let chunk = incoming[*pos..end].to_vec();
                *pos = end;
                Ok(Step::Ready(chunk))
            }
            _ => Err(IO_STATUS_OTHER),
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
            #[cfg(not(target_family = "wasm"))]
            Resource::RealStream(stream) => match stream.write(bytes) {
                Ok(n) => Ok(Step::Ready(n)),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(Step::Pending),
                Err(e) => Err(io_error_status(e)),
            },
            Resource::VirtualConn { sent, .. } => {
                sent.extend_from_slice(bytes);
                Ok(Step::Ready(bytes.len()))
            }
            _ => Err(IO_STATUS_OTHER),
        }
    }

    /// Accept one connection from a listener, yielding the new connection's resource. Pending when
    /// no connection is waiting.
    pub fn accept(&mut self) -> Result<Step<Resource>, i64> {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Resource::RealListener(listener) => match listener.accept() {
                Ok((stream, _)) => Ok(Step::Ready(Resource::RealStream(stream))),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(Step::Pending),
                Err(e) => Err(io_error_status(e)),
            },
            Resource::VirtualListener { pending } => {
                if pending.is_empty() {
                    return Ok(Step::Pending);
                }
                let spec = pending.remove(0);
                Ok(Step::Ready(Resource::VirtualConn {
                    incoming: spec.incoming,
                    pos: 0,
                    pend_next: spec.pend_reads,
                    sent: Vec::new(),
                    max_read: spec.max_read,
                }))
            }
            _ => Err(IO_STATUS_OTHER),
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
            _ => Err(IO_STATUS_OTHER),
        }
    }
}

/// The network capability: where sockets come from and how the poller waits. `Real` uses
/// non-blocking OS sockets with a persistent mio poller (the thin epoll/kqueue/IOCP layer the I/O
/// design allows). `Virtual` is scripted for tests: connections to accept, their inbound bytes,
/// and a log of everything programs sent. `Denied` refuses to listen and is the default, so an
/// embedder opts in, and the wasm build never has sockets.
#[derive(Debug)]
pub enum Network {
    #[cfg(not(target_family = "wasm"))]
    Real(RealNet),
    Virtual(VirtualNet),
    Denied,
}

#[derive(Debug, Default)]
pub struct VirtualNet {
    /// Connections the scripted listener will accept, in order.
    pub connections: Vec<VirtualConnSpec>,
    /// Bytes each closed connection had been sent, committed at close, for test assertions.
    pub sent: Vec<Vec<u8>>,
}

#[cfg(not(target_family = "wasm"))]
pub struct RealNet {
    poll: mio::Poll,
    events: mio::Events,
}

#[cfg(not(target_family = "wasm"))]
impl std::fmt::Debug for RealNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RealNet(mio poller)")
    }
}

#[cfg(not(target_family = "wasm"))]
impl RealNet {
    fn new() -> Result<Self, i64> {
        let poll = mio::Poll::new().map_err(io_error_status)?;
        Ok(Self {
            poll,
            events: mio::Events::with_capacity(64),
        })
    }
}

impl Network {
    /// A real network with its poller. Fallible: the poller itself is an OS resource.
    #[cfg(not(target_family = "wasm"))]
    pub fn real() -> Result<Self, i64> {
        RealNet::new().map(Network::Real)
    }

    /// Bind a listening socket, non-blocking. The scripted backend seeds the listener with its
    /// queued connections. Denied refuses with a permission status.
    pub fn listen(&mut self, port: u16) -> Result<Resource, i64> {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Network::Real(_) => {
                // mio's bind sets SO_REUSEADDR, so a quickly restarted server does not trip over
                // its predecessor's TIME_WAIT sockets.
                let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
                mio::net::TcpListener::bind(addr)
                    .map(Resource::RealListener)
                    .map_err(io_error_status)
            }
            Network::Virtual(net) => Ok(Resource::VirtualListener {
                pending: std::mem::take(&mut net.connections),
            }),
            Network::Denied => Err(IO_STATUS_PERMISSION),
        }
    }

    /// Register a freshly inserted socket with the poller so `wait` can wake on its readiness.
    /// The token is the handle's slot index, unique among live slots. Non-socket resources and
    /// non-real backends need no registration.
    pub fn register(&mut self, handle: i64, resource: &mut Resource) {
        #[cfg(not(target_family = "wasm"))]
        if let Network::Real(net) = self {
            let (index, _) = unpack(handle);
            let token = mio::Token(index);
            let interest = mio::Interest::READABLE | mio::Interest::WRITABLE;
            let _ = match resource {
                Resource::RealListener(l) => net.poll.registry().register(l, token, interest),
                Resource::RealStream(s) => net.poll.registry().register(s, token, interest),
                _ => Ok(()),
            };
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = (handle, resource);
        }
    }

    /// Backend-specific close: deregister a real socket from the poller, commit a virtual
    /// connection's sent bytes for test assertions.
    pub fn close(&mut self, resource: Resource) {
        match (self, resource) {
            #[cfg(not(target_family = "wasm"))]
            (Network::Real(net), Resource::RealListener(mut l)) => {
                let _ = net.poll.registry().deregister(&mut l);
            }
            #[cfg(not(target_family = "wasm"))]
            (Network::Real(net), Resource::RealStream(mut s)) => {
                let _ = net.poll.registry().deregister(&mut s);
            }
            (Network::Virtual(net), Resource::VirtualConn { sent, .. }) => {
                net.sent.push(sent);
            }
            _ => {}
        }
    }

    /// Park until the poller reports any socket event or the timeout passes. Returns whether
    /// another advance pass can make progress. The real backend parks on its poller. The scripted
    /// backend has no poller but its pends drain one per advance, so it hands control straight
    /// back and the caller re-advances (a finite script always terminates). Denied can never make
    /// progress, and the caller must report timeout instead of spinning.
    pub fn wait(&mut self, timeout: Option<std::time::Duration>) -> bool {
        match self {
            #[cfg(not(target_family = "wasm"))]
            Network::Real(net) => {
                let _ = net.poll.poll(&mut net.events, timeout);
                true
            }
            Network::Virtual(_) => true,
            Network::Denied => false,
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
            Step::Pending | Step::PendingProgress => panic!("unexpected pending"),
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
        assert!(
            matches!(step, Step::PendingProgress),
            "first read pends, consuming the scripted pend"
        );
        let op = table.insert_op(file, OpAction::FileRead { max: 8 });

        let mut net = Network::Denied;
        assert_eq!(
            advance_op(&mut table, &mut net, op).expect("advance"),
            Advance::Completed
        );
        match table.take_op_outcome(op).expect("fetch") {
            OpOutcome::Bytes(b) => assert_eq!(b, b"abc"),
            other => panic!("unexpected outcome: {other:?}"),
        }
        assert!(table.take_op_outcome(op).is_err(), "second fetch is stale");
        assert_eq!(table.live_count(), 1, "only the file handle survives");
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn real_socket_round_trip_through_ops() {
        // The full real-network path: listen on an ephemeral port, a peer connects and sends,
        // accept and recv complete through op advancement with genuine poller waits, and the
        // reply reaches the peer. This is the substrate the whole I/O design stands on.
        use std::io::{Read as _, Write as _};

        let mut network = Network::real().expect("poller");
        let mut table = HandleTable::default();

        let resource = network.listen(0).expect("bind");
        let port = match &resource {
            Resource::RealListener(l) => l.local_addr().expect("addr").port(),
            other => panic!("unexpected resource: {other:?}"),
        };
        let listener = table.insert(HandleKind::Listener, resource);
        if let Ok(r) = table.get_mut(listener, HandleKind::Listener) {
            network.register(listener, r);
        }

        let peer = std::thread::spawn(move || {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect");
            s.write_all(b"ping").expect("send");
            let mut buf = [0u8; 16];
            let n = s.read(&mut buf).expect("reply");
            buf[..n].to_vec()
        });

        // Accept, waiting on the poller until the peer's connection lands.
        let accept_op = table.insert_op(listener, OpAction::Accept);
        let conn = loop {
            if advance_op(&mut table, &mut network, accept_op).expect("advance") == Advance::Completed {
                match table.take_op_outcome(accept_op).expect("fetch") {
                    OpOutcome::Handle(h) => break h,
                    other => panic!("unexpected outcome: {other:?}"),
                }
            }
            network.wait(Some(std::time::Duration::from_millis(500)));
        };

        // Recv the peer's bytes the same way.
        let recv_op = table.insert_op(conn, OpAction::Recv { max: 16 });
        let bytes = loop {
            if advance_op(&mut table, &mut network, recv_op).expect("advance") == Advance::Completed {
                match table.take_op_outcome(recv_op).expect("fetch") {
                    OpOutcome::Bytes(b) => break b,
                    other => panic!("unexpected outcome: {other:?}"),
                }
            }
            network.wait(Some(std::time::Duration::from_millis(500)));
        };
        assert_eq!(bytes, b"ping");

        // Reply and close, then the peer should observe the bytes.
        let send_op = table.insert_op(conn, OpAction::Send { data: b"pong".to_vec() });
        loop {
            if advance_op(&mut table, &mut network, send_op).expect("advance") == Advance::Completed {
                match table.take_op_outcome(send_op).expect("fetch") {
                    OpOutcome::Count(4) => break,
                    other => panic!("unexpected outcome: {other:?}"),
                }
            }
            network.wait(Some(std::time::Duration::from_millis(500)));
        }
        network.close(table.remove(conn, HandleKind::Connection).expect("close conn"));
        network.close(table.remove(listener, HandleKind::Listener).expect("close listener"));

        assert_eq!(peer.join().expect("peer"), b"pong");
    }

    #[test]
    fn virtual_listener_scripts_connections_and_captures_sends() {
        let mut network = Network::Virtual(VirtualNet {
            connections: vec![VirtualConnSpec {
                max_read: 0,
                incoming: b"hello".to_vec(),
                pend_reads: 1,
            }],
            sent: Vec::new(),
        });
        let mut table = HandleTable::default();

        let listener = {
            let resource = network.listen(0).expect("listen");
            table.insert(HandleKind::Listener, resource)
        };

        // Accept is ready (one scripted connection queued).
        let accept_op = table.insert_op(listener, OpAction::Accept);
        assert_eq!(
            advance_op(&mut table, &mut network, accept_op).expect("advance"),
            Advance::Completed
        );
        let conn = match table.take_op_outcome(accept_op).expect("fetch") {
            OpOutcome::Handle(h) => h,
            other => panic!("unexpected outcome: {other:?}"),
        };

        // The scripted read pends once (the first advance consumes the pend, reporting progress),
        // then delivers.
        let recv_op = table.insert_op(conn, OpAction::Recv { max: 16 });
        assert_eq!(
            advance_op(&mut table, &mut network, recv_op).expect("advance"),
            Advance::Progressed
        );
        assert_eq!(
            advance_op(&mut table, &mut network, recv_op).expect("advance"),
            Advance::Completed
        );
        match table.take_op_outcome(recv_op).expect("fetch") {
            OpOutcome::Bytes(b) => assert_eq!(b, b"hello"),
            other => panic!("unexpected outcome: {other:?}"),
        }

        // Send captures, close commits to the network log.
        table
            .get_mut(conn, HandleKind::Connection)
            .expect("live")
            .write(b"reply")
            .expect("write");
        network.close(table.remove(conn, HandleKind::Connection).expect("close"));
        match &network {
            Network::Virtual(net) => assert_eq!(net.sent, vec![b"reply".to_vec()]),
            other => panic!("unexpected network: {other:?}"),
        }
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

        let mut net = Network::Denied;
        assert_eq!(
            advance_op(&mut table, &mut net, op).expect("advance"),
            Advance::Completed,
            "completes with the error outcome"
        );
        match table.take_op_outcome(op).expect("fetch") {
            OpOutcome::Failed(code) => assert_eq!(code, IO_STATUS_OTHER),
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
}
