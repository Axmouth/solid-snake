# A file server on std.http: implement Handler on a type, hand it to http_serve, and every
# connection is served by its own green thread while the handler reads as plain blocking code.
# Run it with the CLI:
#
#   cargo run -p solid-snake-compiler -- examples/http_server.ss
#   curl http://127.0.0.1:18080/README.md
#
# Sandboxed runs (tests, the golden harness, wasm) have no network capability, so the program
# reports the denial and exits, deterministically.

import std.http

type FileServer(Handler):
    root: String

    def handle(self, req: Request) -> Result[Response, Error]:
        if req.method != "GET":
            return Ok(http_error(405))
        if len(req.path) < 2:
            return Ok(http_bad_request("name a file, like /README.md\n"))
        let file = substring(req.path, 1, len(req.path))
        match read_file(file):
            case Ok(body):
                return Ok(http_ok(body))
            case Err(e):
                return Ok(http_not_found("not found: " + file + "\n"))

match listen(18080):
    case Ok(server):
        print("serving on http://127.0.0.1:18080")
        spawn http_serve(server, FileServer("."))
        scheduler_run()
    case Err(e):
        print("cannot bind: no network capability")
