# HTTP profiling harness

Scripts for measuring the HTTP server's single-core throughput, syscalls, and memory. See
`plans/PROFILING.md` for the method and the recorded findings. Always build `--release`, since a
debug build is about six times slower.

## Servers

- `hello_server.ss` uses the full `std.http` library with a fixed-response handler (the realistic
  parse-inclusive path).
- `srv_perreq.ss` is a raw socket server, connection per request, no parsing (isolates socket and
  scheduler cost).
- `srv_ka.ss` is a raw socket keep-alive server (many requests per connection).

Run one, for example:

```
cargo build --release -p solid-snake-compiler
./target/release/solid-snake-compiler tools/profiling/hello_server.ss &
```

## Load clients

- `load.py TOTAL CONC` opens one connection per request.
- `load_ka.py TOTAL CONC` reuses a connection for many requests and frames responses by
  Content-Length. Use it against `srv_ka.ss`.

```
python3 tools/profiling/load.py 6000 16      # against hello_server.ss or srv_perreq.ss
python3 tools/profiling/load_ka.py 6000 16   # against srv_ka.ss
```

## Syscalls and memory

```
strace -f -c ./target/release/solid-snake-compiler tools/profiling/hello_server.ss &
# then drive load, then read the histogram strace prints on exit

grep -E 'VmRSS|VmHWM' /proc/<pid>/status    # resident and peak memory
```

The `srv_ka.ss` and `srv_perreq.ss` servers serve a bounded number of connections and then exit, so
the accept count in each file must be at least the number of client connections used.

## Interpreter counters

Build with the `vm-counters` feature to print dispatched instructions, heap allocations, and
incref/decref on exit, then divide by the request count (or subtract two run sizes to cancel fixed
setup). Off by default, so the normal build pays nothing.

```
cargo build --release -p solid-snake-compiler --features vm-counters
./target/release/solid-snake-compiler tools/profiling/hello_server.ss &   # serves a bounded count
python3 tools/profiling/load.py 3000 8
# the server prints: vm-counters: instructions=... allocations=... incref=... decref=...
```

