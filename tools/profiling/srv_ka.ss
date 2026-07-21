def serve_ka(conn: Connection):
    let open = true
    while open:
        match conn.read(4096):
            case Ok(req):
                if len(req) == 0:
                    open = false
                else:
                    conn.write("HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: keep-alive\r\n\r\nhello\n")
            case Err(e):
                open = false
    conn.close()

def accept_loop(server: Listener, count: Int):
    let served = 0
    while served < count:
        match server.accept():
            case Ok(conn):
                spawn serve_ka(conn)
                served = served + 1
            case Err(e):
                served = count
    server.close()

match listen(18080):
    case Ok(server):
        print("serving")
        spawn accept_loop(server, 64)
        scheduler_run()
    case Err(e):
        print("no network")
