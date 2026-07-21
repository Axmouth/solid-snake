# std.http: an HTTP/1.1 server library on the concurrency substrate. A server is a type
# implementing Handler plus one http_serve call; each connection is served by its own green
# thread, and the handler reads as plain blocking code. Version 1 answers every request with
# Connection: close, which is spec-correct (a server may always close); keep-alive, chunked
# transfer encoding, and TLS are deliberate deferrals. Design: plans/HTTP.md.

# Lowercase ASCII letters, leaving every other byte untouched. Header names are looked up
# case-insensitively by lowercasing at parse time, which HTTP permits. Built on byte_at plus an
# alphabet lookup because no byte-to-string primitive exists and header names are short.
def http_lower(s: String) -> String:
    let out = str_buf()
    let i = 0
    while i < len(s):
        let b = byte_at(s, i)
        if b >= 65 and b <= 90:
            buf_push(out, substring("abcdefghijklmnopqrstuvwxyz", b - 65, b - 64))
        else:
            buf_push(out, char_at(s, i))
        i = i + 1
    return buf_str(out)

# The first position of `needle` in `s` at or after `start`, or -1. The prelude's index_of finds
# single characters; header parsing needs the two-byte and four-byte terminators.
def http_find(s: String, needle: String, start: Int) -> Int:
    let n = len(needle)
    let last = len(s) - n
    let i = start
    while i <= last:
        let j = 0
        let matched = true
        while j < n:
            if byte_at(s, i + j) != byte_at(needle, j):
                matched = false
                break
            j = j + 1
        if matched:
            return i
        i = i + 1
    return 0 - 1

# Strip leading spaces and tabs: header values arrive as "Host: example.com" and the value
# starts after optional whitespace.
def http_trim_left(s: String) -> String:
    let i = 0
    while i < len(s):
        let b = byte_at(s, i)
        if b != 32 and b != 9:
            return substring(s, i, len(s))
        i = i + 1
    return ""

# Drop carriage returns and line feeds. Header names and values pass through here so a value
# built from client-controlled bytes (a reflected request body) cannot terminate its line early
# and inject headers or a premature body into the response.
def http_strip_crlf(s: String) -> String:
    let out = str_buf()
    let i = 0
    while i < len(s):
        let b = byte_at(s, i)
        if b != 13 and b != 10:
            buf_push(out, char_at(s, i))
        i = i + 1
    return buf_str(out)

def http_status_text(status: Int) -> String:
    if status == 200:
        return "OK"
    if status == 201:
        return "Created"
    if status == 204:
        return "No Content"
    if status == 301:
        return "Moved Permanently"
    if status == 302:
        return "Found"
    if status == 400:
        return "Bad Request"
    if status == 403:
        return "Forbidden"
    if status == 404:
        return "Not Found"
    if status == 405:
        return "Method Not Allowed"
    if status == 413:
        return "Payload Too Large"
    if status == 431:
        return "Request Header Fields Too Large"
    if status == 500:
        return "Internal Server Error"
    return "Status"

# A response under construction. Extra headers are an append-only preformatted block rather than
# a map because the server only ever writes them, and serialization needs iteration, which maps
# do not offer yet.
type Response:
    status: Int
    extra_headers: String
    body: String

    # A copy carrying one more header line. Names keep their casing (the author's choice), and
    # both name and value are stripped of CR and LF so client-derived strings cannot split the
    # response. Content-Length and Connection are always emitted by serialize and must not be
    # added here.
    def with_header(self, name: String, value: String) -> Response:
        let safe_name = http_strip_crlf(name)
        let safe_value = http_strip_crlf(value)
        return Response(self.status, self.extra_headers + safe_name + ": " + safe_value + "\r\n", self.body)

    # The full wire form: status line with standard status text, a correct Content-Length, any
    # extra headers, and Connection: close (version 1 closes after every response, which is
    # spec-correct and defers keep-alive without lying to the client).
    def serialize(self) -> String:
        let head = "HTTP/1.1 " + str(self.status) + " " + http_status_text(self.status) + "\r\n"
        head = head + "Content-Length: " + str(len(self.body)) + "\r\n"
        head = head + self.extra_headers
        head = head + "Connection: close\r\n\r\n"
        return head + self.body

def http_response(status: Int, body: String) -> Response:
    return Response(status, "", body)

def http_ok(body: String) -> Response:
    return http_response(200, body)

def http_not_found(body: String) -> Response:
    return http_response(404, body)

def http_bad_request(body: String) -> Response:
    return http_response(400, body)

def http_error(status: Int) -> Response:
    return http_response(status, http_status_text(status) + "\n")

# One parsed request. Header keys are lowercased; look them up through `header`.
type Request:
    method: String
    path: String
    version: String
    headers: Map[String, String]
    body: String

    def header(self, name: String) -> Option[String]:
        let key = http_lower(name)
        if has(self.headers, key):
            return Some(self.headers[key])
        return None

# What reading a request produced: a request, a refusal the server should write back before
# closing, or a connection that ended without a request (clean disconnect or transport error).
enum HttpRead:
    HttpParsed(Request)
    HttpRefused(Response)
    HttpClosed

# The parser enforces caps so hostile input cannot buffer without limit: the header block
# (request line, headers, and the terminator itself) may be at most 8192 bytes, a declared body
# at most 1048576. Refusals answer 431 and 413. The cap is chunk-independent: whether bytes
# arrive whole or one at a time, the same request is accepted or refused.
def http_header_cap() -> Int:
    return 8192

def http_body_cap() -> Int:
    return 1048576

# A buffered reader over a connection. Reads accumulate here, and a parsed request consumes
# exactly its own bytes: whatever follows the body stays in the buffer, so a future keep-alive
# loop can parse the next request from the same reader without losing pipelined bytes.
type HttpReader:
    conn: Connection
    buffer: String

    # Grow the buffer by one read. Ok(true) means bytes arrived, Ok(false) means end of stream.
    def fill(self) -> Result[Bool, Error]:
        match self.conn.read(4096):
            case Ok(chunk):
                if len(chunk) == 0:
                    return Ok(false)
                self.buffer = self.buffer + chunk
                return Ok(true)
            case Err(e):
                return Err(e)

    # One full request off the stream: accumulate to the header terminator, parse the request
    # line and headers, then take exactly Content-Length body bytes.
    def read_request(self) -> HttpRead:
        let header_end = http_find(self.buffer, "\r\n\r\n", 0)
        while header_end < 0:
            # No terminator anywhere in the buffer: once the buffer holds cap bytes, any future
            # terminator would end past the cap (its start is at least len - 3), so refusing now
            # gives the same answer any chunking would.
            if len(self.buffer) >= http_header_cap():
                return HttpRefused(http_error(431))
            match self.fill():
                case Ok(grew):
                    if not grew:
                        if len(self.buffer) == 0:
                            return HttpClosed
                        return HttpRefused(http_error(400))
                case Err(e):
                    return HttpClosed
            header_end = http_find(self.buffer, "\r\n\r\n", 0)
        if header_end + 4 > http_header_cap():
            return HttpRefused(http_error(431))

        let head_block = substring(self.buffer, 0, header_end)
        self.buffer = substring(self.buffer, header_end + 4, len(self.buffer))

        # Request line: METHOD SP TARGET SP VERSION, exactly.
        let line_end = http_find(head_block, "\r\n", 0)
        let request_line = head_block
        if line_end >= 0:
            request_line = substring(head_block, 0, line_end)
        let parts = split(request_line, " ")
        if len(parts) != 3:
            return HttpRefused(http_error(400))
        let method = parts[0]
        let path = parts[1]
        let version = parts[2]
        if len(method) == 0 or len(path) == 0 or not starts_with(version, "HTTP/"):
            return HttpRefused(http_error(400))

        # Header lines: name ":" optional-whitespace value. A line with no colon is malformed.
        let headers: Map[String, String] = map()
        let cursor = line_end + 2
        while line_end >= 0 and cursor < len(head_block):
            let next_end = http_find(head_block, "\r\n", cursor)
            let line = ""
            if next_end < 0:
                line = substring(head_block, cursor, len(head_block))
                cursor = len(head_block)
            else:
                line = substring(head_block, cursor, next_end)
                cursor = next_end + 2
            let colon = index_of(line, ":")
            if colon < 1:
                return HttpRefused(http_error(400))
            let name = http_lower(substring(line, 0, colon))
            let value = http_trim_left(substring(line, colon + 1, len(line)))
            # Conflicting lengths would desynchronize body framing, so a repeated
            # content-length is malformed rather than last-one-wins.
            if name == "content-length" and has(headers, name):
                return HttpRefused(http_error(400))
            set(headers, name, value)

        # The body is exactly Content-Length bytes; absent means zero. An unparsable or negative
        # length is malformed, an oversized one is refused before any buffering.
        let content_length = 0
        if has(headers, "content-length"):
            match parse_int(headers["content-length"]):
                case Ok(n):
                    content_length = n
                case Err(e):
                    return HttpRefused(http_error(400))
            if content_length < 0:
                return HttpRefused(http_error(400))
            if content_length > http_body_cap():
                return HttpRefused(http_error(413))
        while len(self.buffer) < content_length:
            match self.fill():
                case Ok(grew):
                    if not grew:
                        return HttpRefused(http_error(400))
                case Err(e):
                    return HttpClosed
        let body = substring(self.buffer, 0, content_length)
        self.buffer = substring(self.buffer, content_length, len(self.buffer))

        return HttpParsed(Request(method, path, version, headers, body))

def http_reader(conn: Connection) -> HttpReader:
    return HttpReader(conn, "")

# What a server implements. A handler returning Err answers 500: the failure is the handler's,
# not the client's, and the server keeps serving.
protocol Handler:
    def handle(self, req: Request) -> Result[Response, Error]

# One connection's whole life, run as its own task: read a request, dispatch, answer, close.
# Malformed input gets its refusal response, a dead connection closes silently, and nothing here
# can take down the accept loop.
def http_conn_task[H: Handler](conn: Connection, handler: H):
    let reader = http_reader(conn)
    match reader.read_request():
        case HttpParsed(req):
            match handler.handle(req):
                case Ok(resp):
                    conn.write(resp.serialize())
                case Err(e):
                    conn.write(http_error(500).serialize())
        case HttpRefused(resp):
            conn.write(resp.serialize())
        case HttpClosed:
            conn.close()
            return
    conn.close()

# Serve a bounded number of connections, then close the listener and return. The bounded form
# exists because tests and finite scripts need a server that ends; the unbounded form below is
# the production shape. Run either from a task, with scheduler_run() in main.
def http_serve_n[H: Handler](server: Listener, handler: H, count: Int):
    let served = 0
    while served < count:
        match server.accept():
            case Ok(conn):
                spawn http_conn_task(conn, handler)
                served = served + 1
            case Err(e):
                served = count
    server.close()

# Serve forever (until accept fails, which closes the listener and returns).
def http_serve[H: Handler](server: Listener, handler: H):
    let running = true
    while running:
        match server.accept():
            case Ok(conn):
                spawn http_conn_task(conn, handler)
            case Err(e):
                running = false
    server.close()
