# A concurrent HTTP server on green threads: every connection is served by its own task, on one
# thread, with no callbacks and no async keywords. Run it with the CLI:
#
#   cargo run -p solid-snake-compiler -- examples/web_server.ss
#   curl http://127.0.0.1:18080/README.md
#
# Sandboxed runs (tests, the golden harness, wasm) have no network capability, so the program
# reports the denial and exits, deterministically.

# The path of a request line such as "GET /index.html HTTP/1.0", or "" when malformed.
def request_path(request: String) -> String:
    let parts = split(request, " ")
    if len(parts) < 2:
        return ""
    return parts[1]

def http_response(status: String, body: String) -> String:
    let head = "HTTP/1.0 " + status + "\r\n"
    head = head + "Content-Length: " + str(len(body)) + "\r\n"
    head = head + "Connection: close\r\n\r\n"
    return head + body

# Read one request and answer it: the named file's contents, a 404 when it cannot be read, or a
# 400 for a request line with no path.
def serve(conn: Connection):
    match conn.read(4096):
        case Ok(request):
            let path = request_path(request)
            if len(path) == 0:
                conn.write(http_response("400 Bad Request", "bad request\n"))
            else:
                let file = substring(path, 1, len(path))
                match read_file(file):
                    case Ok(body):
                        conn.write(http_response("200 OK", body))
                    case Err(e):
                        conn.write(http_response("404 Not Found", "not found: " + file + "\n"))
        case Err(e):
            print("read failed")
    conn.close()

# The accept loop runs as a task so its blocking-looking accept parks in the scheduler rather
# than the kernel, and every connection gets its own task. `serve` is unchanged from the
# single-connection version: that is the colorless promise, concurrency arrived and no I/O code
# was rewritten.
def acceptor(server: Listener):
    while true:
        match server.accept():
            case Ok(conn):
                spawn serve(conn)
            case Err(e):
                print("accept failed")

match listen(18080):
    case Ok(server):
        print("serving on http://127.0.0.1:18080")
        spawn acceptor(server)
        scheduler_run()
    case Err(e):
        print("cannot bind: no network capability")
