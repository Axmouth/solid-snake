import std.http

type Hello(Handler):
    tag: Int

    def handle(self, req: Request) -> Result[Response, Error]:
        return Ok(http_ok("hello\n"))

match listen(18080):
    case Ok(server):
        print("serving")
        spawn http_serve_n(server, Hello(0), 3000)
        scheduler_run()
        print("done")
    case Err(e):
        print("no network")
